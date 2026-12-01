//! A polling driver for the generator, run against a register file in memory.
//!
//! On a board, `RegisterAccess::read` and `write` are volatile 32-bit accesses at the register
//! window's base plus the offset. Here they reach `SimulatedGenerator`, which answers each command
//! the way the block does, so the sequence runs with `cargo run --example polling_driver` on any
//! host.
//!
//! The sequence, in the order the crate's README gives it:
//!
//! 1. Bring-up: `sequence::bring_up` writes `MODE_256_BIT_OUTPUT`, clears every documented bit of
//!    the interrupt status register, then asks for a reseed and waits until it is done.
//! 2. Each generation: `sequence::generate` writes `CONTROL_COMMAND_GENERATE`, polls until
//!    `generation_outcome` stops answering `NotReady`, reads the eight words, and acknowledges
//!    `RAND_RDY` after them. This driver reseeds and retries after a lockup or an unseeded core,
//!    bounded.
//! 3. A `Pool` serves the bytes of each generation once, and asks for the next when it runs dry.

use jh7110_entropy::sequence::{self, RegisterAccess, SequenceError};
use jh7110_entropy::{
    CONTROL_COMMAND_GENERATE, CONTROL_COMMAND_RESEED, INTERRUPT_STATUS_RANDOM_NUMBER_READY,
    INTERRUPT_STATUS_SEED_DONE, MODE_256_BIT_OUTPUT, Pool, STATUS_256_BIT_OUTPUT,
    STATUS_GENERATING, STATUS_RESEEDING, STATUS_SEEDED, registers,
};

/// How many polls a command gets before the driver gives up on it. A board's own measurement sets
/// this; the README's hardware evidence gives one board's times.
const POLL_BOUND: u32 = 1_000;

/// How many times a generation is retried after a lockup or an unseeded answer.
const RETRY_BOUND: u32 = 3;

/// The registers of one generator, as a word array indexed by offset, and a counter standing in for
/// its random source.
struct SimulatedGenerator {
    words: [u32; 32],
    /// Polls left before the command in flight completes.
    busy_polls: u32,
    /// What the command in flight leaves behind when it completes.
    pending: u32,
    counter: u32,
}

impl SimulatedGenerator {
    fn new() -> Self {
        SimulatedGenerator {
            words: [0; 32],
            busy_polls: 0,
            pending: 0,
            counter: 1,
        }
    }

    fn index(offset: u32) -> usize {
        usize::try_from(offset / 4).expect("a register offset fits a usize")
    }

    /// A command runs for two polls of the status register.
    fn start(&mut self, command: u32) {
        let status = &mut self.words[Self::index(registers::STATUS_REGISTER)];
        match command {
            CONTROL_COMMAND_GENERATE => *status |= STATUS_GENERATING,
            CONTROL_COMMAND_RESEED => *status |= STATUS_RESEEDING,
            _ => return,
        }
        self.pending = command;
        self.busy_polls = 2;
    }

    fn complete(&mut self) {
        let status = Self::index(registers::STATUS_REGISTER);
        let interrupt_status = Self::index(registers::INTERRUPT_STATUS_REGISTER);
        self.words[status] &= !(STATUS_GENERATING | STATUS_RESEEDING);
        if self.pending == CONTROL_COMMAND_RESEED {
            self.words[status] |= STATUS_SEEDED;
            self.words[interrupt_status] |= INTERRUPT_STATUS_SEED_DONE;
        } else {
            let first = Self::index(registers::RANDOM_NUMBER_0_REGISTER);
            for word in &mut self.words[first..first + 8] {
                self.counter = self
                    .counter
                    .wrapping_mul(0x0101_0101)
                    .wrapping_add(0x9e37_79b9);
                *word = self.counter;
            }
            self.words[interrupt_status] |= INTERRUPT_STATUS_RANDOM_NUMBER_READY;
        }
    }
}

impl RegisterAccess for SimulatedGenerator {
    fn read(&mut self, offset: u32) -> u32 {
        if offset == registers::STATUS_REGISTER && self.busy_polls > 0 {
            self.busy_polls -= 1;
            if self.busy_polls == 0 {
                self.complete();
            }
        }
        self.words[Self::index(offset)]
    }

    fn write(&mut self, offset: u32, value: u32) {
        match offset {
            registers::CONTROL_REGISTER => self.start(value),
            registers::MODE_REGISTER => {
                self.words[Self::index(offset)] = value;
                let status = &mut self.words[Self::index(registers::STATUS_REGISTER)];
                if value & MODE_256_BIT_OUTPUT != 0 {
                    *status |= STATUS_256_BIT_OUTPUT;
                } else {
                    *status &= !STATUS_256_BIT_OUTPUT;
                }
            }
            // Write-1-to-clear.
            registers::INTERRUPT_STATUS_REGISTER => self.words[Self::index(offset)] &= !value,
            _ => self.words[Self::index(offset)] = value,
        }
    }
}

/// Step 2: one generation, after a reseed when the last one locked up or found the core
/// unseeded, bounded. The error says why the generator gave up; the pool hands it back unchanged.
fn generate(device: &mut SimulatedGenerator) -> Result<[u8; 32], SequenceError> {
    let mut last = SequenceError::GenerationTimedOut;
    for _ in 0..RETRY_BOUND {
        match sequence::generate(device, POLL_BOUND) {
            Err(error @ (SequenceError::Lockup | SequenceError::Unseeded)) => {
                last = error;
                sequence::reseed(device, POLL_BOUND)?;
            }
            // Polling again cannot change the width; bring-up writes it.
            Err(error @ SequenceError::WrongOutputWidth) => {
                last = error;
                sequence::bring_up(device, POLL_BOUND)?;
            }
            answer => return answer,
        }
    }
    Err(last)
}

fn main() {
    let mut device = SimulatedGenerator::new();
    sequence::bring_up(&mut device, POLL_BOUND).expect("bring-up");

    // Step 3: 48 bytes straddle two generations; the pool hides the seam.
    let mut pool = Pool::new();
    let mut out = [0u8; 48];
    pool.take_into(&mut out, &mut || generate(&mut device))
        .expect("the generator stopped answering");
    println!("{} bytes: {out:02x?}", out.len());
    println!("{} bytes left in the pool", pool.remaining_bytes());
}
