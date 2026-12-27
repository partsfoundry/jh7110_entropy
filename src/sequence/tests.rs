//! The sequences against a register file in memory that answers each command the way the block
//! does, and logs every access so a test can check the order.

use super::*;
use crate::{
    INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP as LOCKUP,
    INTERRUPT_STATUS_RANDOM_NUMBER_READY as RAND_RDY, STATUS_256_BIT_OUTPUT, STATUS_SEEDED,
};

/// One register access, in the order the sequence made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Read(u32),
    Write(u32, u32),
}

/// How the next generation ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Words,
    Lockup,
}

struct Simulated {
    words: [u32; 32],
    /// Polls of `STAT` left before the command in flight completes.
    busy_polls: u32,
    /// What the command in flight is.
    pending: u32,
    /// How many polls of `STAT` each new command takes.
    command_polls: u32,
    /// Whether `STAT` shows a command in flight. A block that is slow to raise the bit is `false`.
    shows_busy: bool,
    next_ending: Ending,
    /// The next reseed finishes with the lockup bit set.
    reseed_locks_up: bool,
    log: Vec<Access>,
    /// Set when a command is written while another is in flight.
    command_while_busy: bool,
}

const FIRST_WORDS: [u32; 8] = [
    0x0302_0100,
    0x0706_0504,
    0x0b0a_0908,
    0x0f0e_0d0c,
    0x1312_1110,
    0x1716_1514,
    0x1b1a_1918,
    0x1f1e_1d1c,
];

impl Simulated {
    fn new() -> Self {
        Simulated {
            words: [0; 32],
            busy_polls: 0,
            pending: 0,
            command_polls: 2,
            shows_busy: true,
            next_ending: Ending::Words,
            reseed_locks_up: false,
            log: Vec::new(),
            command_while_busy: false,
        }
    }

    /// Already brought up: seeded, 256-bit, nothing latched.
    fn ready() -> Self {
        let mut device = Self::new();
        device.words[index(registers::MODE_REGISTER)] = MODE_256_BIT_OUTPUT;
        device.words[index(registers::STATUS_REGISTER)] = STATUS_SEEDED | STATUS_256_BIT_OUTPUT;
        device
    }

    fn word(&self, offset: u32) -> u32 {
        self.words[index(offset)]
    }

    fn set_word(&mut self, offset: u32, value: u32) {
        self.words[index(offset)] = value;
    }

    /// Start a command as if a driver before this one had written it.
    fn start_in_flight(&mut self, command: u32, polls: u32) {
        let saved = self.command_polls;
        self.command_polls = polls;
        self.start(command);
        self.command_polls = saved;
    }

    fn commands(&self) -> Vec<u32> {
        self.log
            .iter()
            .filter_map(|access| match *access {
                Access::Write(registers::CONTROL_REGISTER, value) => Some(value),
                _ => None,
            })
            .collect()
    }

    fn position(&self, access: Access) -> usize {
        self.log
            .iter()
            .rposition(|logged| *logged == access)
            .expect("the access was made")
    }

    fn start(&mut self, command: u32) {
        if self.busy_polls > 0 {
            self.command_while_busy = true;
        }
        let bit = match command {
            CONTROL_COMMAND_GENERATE => STATUS_GENERATING,
            CONTROL_COMMAND_RESEED => STATUS_RESEEDING,
            _ => return,
        };
        if self.shows_busy {
            self.words[index(registers::STATUS_REGISTER)] |= bit;
        }
        self.pending = command;
        self.busy_polls = self.command_polls;
    }

    fn complete(&mut self) {
        let status = index(registers::STATUS_REGISTER);
        let interrupt_status = index(registers::INTERRUPT_STATUS_REGISTER);
        self.words[status] &= !(STATUS_GENERATING | STATUS_RESEEDING);
        if self.pending == CONTROL_COMMAND_RESEED {
            self.words[status] |= STATUS_SEEDED;
            self.words[interrupt_status] |= INTERRUPT_STATUS_SEED_DONE;
            if self.reseed_locks_up {
                self.words[interrupt_status] |= LOCKUP;
                self.reseed_locks_up = false;
            }
        } else if self.next_ending == Ending::Lockup {
            self.words[interrupt_status] |= LOCKUP;
            self.next_ending = Ending::Words;
        } else {
            let first = index(registers::RANDOM_NUMBER_0_REGISTER);
            self.words[first..first + 8].copy_from_slice(&FIRST_WORDS);
            self.words[interrupt_status] |= RAND_RDY;
        }
    }
}

fn index(offset: u32) -> usize {
    usize::try_from(offset / 4).expect("a register offset fits a usize")
}

impl RegisterAccess for Simulated {
    fn read(&mut self, offset: u32) -> u32 {
        self.log.push(Access::Read(offset));
        if offset == registers::STATUS_REGISTER && self.busy_polls > 0 {
            self.busy_polls -= 1;
            if self.busy_polls == 0 {
                self.complete();
            }
        }
        self.word(offset)
    }

    fn write(&mut self, offset: u32, value: u32) {
        self.log.push(Access::Write(offset, value));
        match offset {
            registers::CONTROL_REGISTER => self.start(value),
            registers::MODE_REGISTER => {
                self.set_word(offset, value);
                let status = &mut self.words[index(registers::STATUS_REGISTER)];
                if value & MODE_256_BIT_OUTPUT != 0 {
                    *status |= STATUS_256_BIT_OUTPUT;
                } else {
                    *status &= !STATUS_256_BIT_OUTPUT;
                }
            }
            registers::INTERRUPT_STATUS_REGISTER => self.words[index(offset)] &= !value,
            _ => self.set_word(offset, value),
        }
    }
}

const BOUND: u32 = 10;

#[test]
fn bring_up_sets_the_width_clears_the_interrupts_and_seeds() {
    let mut device = Simulated::new();
    device.set_word(registers::INTERRUPT_STATUS_REGISTER, RAND_RDY | LOCKUP);
    assert_eq!(bring_up(&mut device, BOUND), Ok(()));
    assert_eq!(device.word(registers::MODE_REGISTER), MODE_256_BIT_OUTPUT);
    assert_eq!(
        device.word(registers::STATUS_REGISTER),
        STATUS_SEEDED | STATUS_256_BIT_OUTPUT
    );
    assert_eq!(device.word(registers::INTERRUPT_STATUS_REGISTER), 0);
    assert_eq!(device.commands(), [CONTROL_COMMAND_RESEED]);
    assert!(
        device.position(Access::Write(
            registers::INTERRUPT_STATUS_REGISTER,
            INTERRUPT_STATUS_DOCUMENTED_BITS_MASK
        )) < device.position(Access::Write(
            registers::CONTROL_REGISTER,
            CONTROL_COMMAND_RESEED
        ))
    );
}

#[test]
fn generate_serves_the_eight_words_in_order_and_acknowledges_after_them() {
    let mut device = Simulated::ready();
    let bytes = generate(&mut device, BOUND).expect("a generation");
    let expected: Vec<u8> = (0..32).collect();
    assert_eq!(bytes[..], expected[..]);
    assert_eq!(device.word(registers::INTERRUPT_STATUS_REGISTER), 0);
    let acknowledged = device.position(Access::Write(
        registers::INTERRUPT_STATUS_REGISTER,
        RAND_RDY,
    ));
    for offset in RANDOM_NUMBER_REGISTERS {
        assert!(device.position(Access::Read(offset)) < acknowledged);
    }
    assert_eq!(device.commands(), [CONTROL_COMMAND_GENERATE]);
}

#[test]
fn no_command_is_written_while_one_is_in_flight() {
    for command in [CONTROL_COMMAND_GENERATE, CONTROL_COMMAND_RESEED] {
        let mut device = Simulated::ready();
        device.start_in_flight(command, 4);
        assert!(generate(&mut device, BOUND).is_ok());
        let mut device = Simulated::ready();
        device.start_in_flight(command, 4);
        assert_eq!(reseed(&mut device, BOUND), Ok(()));
        let mut device = Simulated::new();
        device.start_in_flight(command, 4);
        assert_eq!(bring_up(&mut device, BOUND), Ok(()));
        assert!(!device.command_while_busy);
        let mode = device.position(Access::Write(registers::MODE_REGISTER, MODE_256_BIT_OUTPUT));
        assert!(
            device.log[..mode]
                .iter()
                .filter(|access| **access == Access::Read(registers::STATUS_REGISTER))
                .count()
                == 4
        );
    }
}

#[test]
fn a_command_in_flight_past_the_bound_is_busy_and_nothing_is_written() {
    for command in [CONTROL_COMMAND_GENERATE, CONTROL_COMMAND_RESEED] {
        let mut device = Simulated::ready();
        device.start_in_flight(command, 3 * BOUND + 1);
        assert_eq!(generate(&mut device, BOUND), Err(SequenceError::Busy));
        assert_eq!(reseed(&mut device, BOUND), Err(SequenceError::Busy));
        assert_eq!(bring_up(&mut device, BOUND), Err(SequenceError::Busy));
        assert!(
            device
                .log
                .iter()
                .all(|access| matches!(access, Access::Read(_)))
        );
    }
    let mut device = Simulated::ready();
    assert_eq!(generate(&mut device, 0), Err(SequenceError::Busy));
    assert!(device.log.is_empty());
}

#[test]
fn the_poll_bound_counts_the_polls_of_the_command() {
    let mut device = Simulated::ready();
    device.command_polls = BOUND;
    assert!(generate(&mut device, BOUND).is_ok());
    let mut device = Simulated::ready();
    device.command_polls = BOUND + 1;
    assert_eq!(
        generate(&mut device, BOUND),
        Err(SequenceError::GenerationTimedOut)
    );
    let mut device = Simulated::ready();
    device.command_polls = BOUND;
    assert_eq!(reseed(&mut device, BOUND), Ok(()));
    let mut device = Simulated::ready();
    device.command_polls = BOUND + 1;
    assert_eq!(
        reseed(&mut device, BOUND),
        Err(SequenceError::ReseedTimedOut)
    );
    let mut device = Simulated::new();
    device.command_polls = BOUND + 1;
    assert_eq!(
        bring_up(&mut device, BOUND),
        Err(SequenceError::ReseedTimedOut)
    );
}

#[test]
fn a_timed_out_generation_is_waited_for_before_the_next_command() {
    let mut device = Simulated::ready();
    device.command_polls = BOUND + 3;
    assert_eq!(
        generate(&mut device, BOUND),
        Err(SequenceError::GenerationTimedOut)
    );
    device.command_polls = 2;
    assert!(generate(&mut device, BOUND).is_ok());
    assert!(!device.command_while_busy);
}

#[test]
fn a_lockup_is_acknowledged_and_a_reseed_clears_it() {
    let mut device = Simulated::ready();
    device.next_ending = Ending::Lockup;
    assert_eq!(generate(&mut device, BOUND), Err(SequenceError::Lockup));
    assert_eq!(
        device.word(registers::INTERRUPT_STATUS_REGISTER) & LOCKUP,
        0
    );
    assert_eq!(reseed(&mut device, BOUND), Ok(()));
    assert!(generate(&mut device, BOUND).is_ok());
}

#[test]
fn a_reseed_that_finishes_locked_up_is_an_error_and_stays_latched() {
    let mut device = Simulated::ready();
    device.reseed_locks_up = true;
    assert_eq!(reseed(&mut device, BOUND), Err(SequenceError::Lockup));
    assert_ne!(
        device.word(registers::INTERRUPT_STATUS_REGISTER) & LOCKUP,
        0
    );
    assert_eq!(generate(&mut device, BOUND), Err(SequenceError::Lockup));
}

#[test]
fn a_lockup_latched_before_a_reseed_is_not_reported_by_it() {
    let mut device = Simulated::ready();
    device.set_word(registers::INTERRUPT_STATUS_REGISTER, LOCKUP);
    assert_eq!(reseed(&mut device, BOUND), Ok(()));
}

#[test]
fn an_unseeded_or_narrow_core_is_refused_without_reading_the_words() {
    let mut device = Simulated::ready();
    device.set_word(registers::STATUS_REGISTER, STATUS_256_BIT_OUTPUT);
    assert_eq!(generate(&mut device, BOUND), Err(SequenceError::Unseeded));
    let mut device = Simulated::ready();
    device.write(registers::MODE_REGISTER, 0);
    assert_eq!(
        generate(&mut device, BOUND),
        Err(SequenceError::WrongOutputWidth)
    );
    for offset in RANDOM_NUMBER_REGISTERS {
        assert!(!device.log.contains(&Access::Read(offset)));
    }
}

#[test]
fn a_latched_bit_from_before_is_cleared_before_the_command() {
    // A block slow to raise its busy bit: without the clear, the first poll would read the stale
    // `RAND_RDY` beside stale words, or the stale `SEED_DONE` before the reseed ran.
    let mut device = Simulated::ready();
    device.shows_busy = false;
    device.set_word(registers::INTERRUPT_STATUS_REGISTER, RAND_RDY);
    assert!(generate(&mut device, BOUND).is_ok_and(|bytes| bytes[31] == 0x1f));
    let mut device = Simulated::new();
    device.shows_busy = false;
    device.set_word(
        registers::INTERRUPT_STATUS_REGISTER,
        INTERRUPT_STATUS_SEED_DONE,
    );
    assert_eq!(reseed(&mut device, BOUND), Ok(()));
    assert_eq!(device.busy_polls, 0);
    assert_ne!(device.word(registers::STATUS_REGISTER) & STATUS_SEEDED, 0);
}

#[test]
fn each_error_has_its_own_lower_case_message() {
    let errors = [
        SequenceError::Busy,
        SequenceError::ReseedTimedOut,
        SequenceError::GenerationTimedOut,
        SequenceError::Lockup,
        SequenceError::Unseeded,
        SequenceError::WrongOutputWidth,
    ];
    let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
    for (i, message) in messages.iter().enumerate() {
        assert!(message.starts_with(|c: char| c.is_ascii_lowercase()));
        assert!(!messages[..i].contains(message));
    }
    assert_eq!(
        messages[0],
        "a command already in flight did not finish within the poll bound"
    );
    let error: &dyn core::error::Error = &SequenceError::Lockup;
    assert!(error.source().is_none());
}
