//! A polling driver for the generator, run against a register file in memory.
//!
//! On a board, `read` and `write` are volatile 32-bit accesses at the register window's base plus
//! the offset. Here they reach `SimulatedGenerator`, which answers each command the way the block
//! does, so the sequence runs with `cargo run --example polling_driver` on any host.
//!
//! The sequence, in the order the crate's README gives it:
//!
//! 1. Bring-up: write `MODE_256_BIT_OUTPUT` to the mode register, clear every documented bit of
//!    the interrupt status register, then ask for a reseed and wait until it is done.
//! 2. Each generation: write `CONTROL_COMMAND_GENERATE`, poll the status and interrupt status
//!    registers until `generation_outcome` stops answering `NotReady`, read the eight words, and
//!    acknowledge `RAND_RDY` by writing it back.
//! 3. A `Pool` serves the bytes of each generation once, and asks for the next when it runs dry.

use jh7110_entropy::{
    CONTROL_COMMAND_GENERATE, CONTROL_COMMAND_RESEED, GenerationOutcome,
    INTERRUPT_STATUS_DOCUMENTED_BITS_MASK, INTERRUPT_STATUS_RANDOM_NUMBER_READY,
    INTERRUPT_STATUS_SEED_DONE, InterruptStatus, MODE_256_BIT_OUTPUT, Pool, STATUS_256_BIT_OUTPUT,
    STATUS_GENERATING, STATUS_RESEEDING, STATUS_SEEDED, Status, generation_outcome, registers,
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

/// Step 1: the width, a clean interrupt status register, and a seeded core.
fn bring_up(device: &mut SimulatedGenerator) -> Result<(), &'static str> {
    device.write(registers::MODE_REGISTER, MODE_256_BIT_OUTPUT);
    device.write(
        registers::INTERRUPT_STATUS_REGISTER,
        INTERRUPT_STATUS_DOCUMENTED_BITS_MASK,
    );
    reseed(device)
}

/// Ask for a reseed and wait for `SEED_DONE`, then acknowledge it.
fn reseed(device: &mut SimulatedGenerator) -> Result<(), &'static str> {
    device.write(registers::CONTROL_REGISTER, CONTROL_COMMAND_RESEED);
    for _ in 0..POLL_BOUND {
        let status = device.read(registers::STATUS_REGISTER);
        let interrupt_status = device.read(registers::INTERRUPT_STATUS_REGISTER);
        if status & STATUS_RESEEDING == 0 && interrupt_status & INTERRUPT_STATUS_SEED_DONE != 0 {
            device.write(
                registers::INTERRUPT_STATUS_REGISTER,
                INTERRUPT_STATUS_SEED_DONE,
            );
            return Ok(());
        }
    }
    Err("the reseed did not finish within the poll bound")
}

/// Step 2: one generation, retried after a lockup or an unseeded core, bounded. The error says
/// why the generator gave up; the pool hands it back unchanged.
fn generate(device: &mut SimulatedGenerator) -> Result<[u8; 32], &'static str> {
    for _ in 0..RETRY_BOUND {
        device.write(registers::CONTROL_REGISTER, CONTROL_COMMAND_GENERATE);
        for _ in 0..POLL_BOUND {
            let status = Status::from_bits(device.read(registers::STATUS_REGISTER));
            let interrupt_status =
                InterruptStatus::from_bits(device.read(registers::INTERRUPT_STATUS_REGISTER));
            let mut random_numbers = [0u32; 8];
            if interrupt_status.bits() & INTERRUPT_STATUS_RANDOM_NUMBER_READY != 0 {
                for (word, offset) in random_numbers
                    .iter_mut()
                    .zip((registers::RANDOM_NUMBER_0_REGISTER..).step_by(4))
                {
                    *word = device.read(offset);
                }
            }
            match generation_outcome(status, interrupt_status, random_numbers) {
                GenerationOutcome::Ready(bytes) => {
                    device.write(
                        registers::INTERRUPT_STATUS_REGISTER,
                        INTERRUPT_STATUS_RANDOM_NUMBER_READY,
                    );
                    return Ok(bytes);
                }
                GenerationOutcome::NotReady => continue,
                GenerationOutcome::Lockup | GenerationOutcome::Unseeded => {
                    reseed(device)?;
                    break;
                }
                // Polling again cannot change the width; the mode register needs writing.
                GenerationOutcome::WrongOutputWidth => {
                    device.write(registers::MODE_REGISTER, MODE_256_BIT_OUTPUT);
                    break;
                }
                // An answer a later version of the crate adds: not bytes, so ask again.
                _ => break,
            }
        }
    }
    Err("no generation completed within the retry bound")
}

fn main() {
    let mut device = SimulatedGenerator::new();
    bring_up(&mut device).expect("bring-up");

    // Step 3: 48 bytes straddle two generations; the pool hides the seam.
    let mut pool = Pool::new();
    let mut out = [0u8; 48];
    pool.take_into(&mut out, &mut || generate(&mut device))
        .expect("the generator stopped answering");
    println!("{} bytes: {out:02x?}", out.len());
    println!("{} bytes left in the pool", pool.remaining_bytes());
}
