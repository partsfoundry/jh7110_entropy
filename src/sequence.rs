//! The bring-up and generation sequences, over register access the caller supplies.
//!
//! [`bring_up`], [`reseed`] and [`generate`] write the commands and poll the status registers in
//! the order the crate's README gives. Each one keeps two rules as code, built on the `STAT` and
//! `ISTAT` bits \[trm\] defines. Both rules are the crate's own choices: the manual states neither,
//! and neither BSD driver keeps them.
//!
//! - **No command while one is in flight.** Before it writes a command, each function polls
//!   `STAT` until neither [`STATUS_GENERATING`] nor [`STATUS_RESEEDING`] is set, and gives up with
//!   [`SequenceError::Busy`], writing nothing, if the poll bound runs out first. \[trm\] gives
//!   those two bits as the generation and reseed in progress.
//! - **`RAND_RDY` is acknowledged after the words.** [`generate`] reads the eight `RAND` words
//!   first and only then writes [`INTERRUPT_STATUS_RANDOM_NUMBER_READY`] back, because the bit is
//!   write-1-to-clear. \[netbsd\] and \[openbsd\] acknowledge first and then read; this crate
//!   reads first, so the bit stays set until the words it announced have been taken. [`generate`] also
//!   clears the bit before it writes the command, so a latched one cannot answer a new request.
//!
//! The caller passes a poll bound to each function: how many polls of `STAT` (and `ISTAT`) one
//! wait may take before it gives up. The crate sets no bound and no interval; the README's
//! hardware evidence gives one board's times. The caller implements [`RegisterAccess`] with
//! volatile reads and writes of its mapped window, and wraps both in its own lock.
//!
//! ```
//! use jh7110_entropy::sequence::{RegisterAccess, SequenceError, bring_up};
//!
//! /// A window whose generation never finishes: every read of `STAT` says one is in flight.
//! struct Stuck;
//!
//! impl RegisterAccess for Stuck {
//!     fn read(&mut self, _offset: u32) -> u32 {
//!         jh7110_entropy::STATUS_GENERATING
//!     }
//!     fn write(&mut self, _offset: u32, _value: u32) {
//!         unreachable!("no command while one is in flight");
//!     }
//! }
//!
//! assert_eq!(bring_up(&mut Stuck, 100), Err(SequenceError::Busy));
//! ```

use crate::{
    CONTROL_COMMAND_GENERATE, CONTROL_COMMAND_RESEED, GenerationOutcome,
    INTERRUPT_STATUS_DOCUMENTED_BITS_MASK, INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
    INTERRUPT_STATUS_RANDOM_NUMBER_READY, INTERRUPT_STATUS_SEED_DONE, InterruptStatus,
    MODE_256_BIT_OUTPUT, STATUS_GENERATING, STATUS_RESEEDING, Status, generation_outcome,
    output_bytes, registers,
};

/// 32-bit access to the generator's register window, at a byte offset from its base: what
/// [`bring_up`], [`reseed`] and [`generate`] need from a driver.
///
/// On a board, `read` and `write` are volatile 32-bit accesses at the window's base plus `offset`;
/// in a test, a register file in memory. The offsets are the constants in
/// [`registers`]. `read` takes `&mut self` because a read of a device register
/// is an access to the device, not a look at memory.
pub trait RegisterAccess {
    /// Read the 32-bit register at `offset`.
    fn read(&mut self, offset: u32) -> u32;
    /// Write `value` to the 32-bit register at `offset`.
    fn write(&mut self, offset: u32, value: u32);
}

/// Why a sequence gave up. Each one leaves the block in a state the next call can start from: a
/// timed-out command is still in flight, and the next call waits for it before writing its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SequenceError {
    /// A command already in flight did not finish within the poll bound, so no command was
    /// written.
    Busy,
    /// The reseed did not report `SEED_DONE` within the poll bound.
    ReseedTimedOut,
    /// The generation did not finish within the poll bound.
    GenerationTimedOut,
    /// [`GenerationOutcome::Lockup`]: the lockup bit is acknowledged, and a [`reseed`] comes next.
    Lockup,
    /// [`GenerationOutcome::Unseeded`]: a [`reseed`] comes next.
    Unseeded,
    /// [`GenerationOutcome::WrongOutputWidth`]: [`bring_up`] writes the width.
    WrongOutputWidth,
}

impl core::fmt::Display for SequenceError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::Busy => "a command already in flight did not finish within the poll bound",
            Self::ReseedTimedOut => "the reseed did not finish within the poll bound",
            Self::GenerationTimedOut => "the generation did not finish within the poll bound",
            Self::Lockup => "the generator reported a lockup",
            Self::Unseeded => "the generator is not seeded",
            Self::WrongOutputWidth => "the generator answers 128 bits, not 256",
        })
    }
}

impl core::error::Error for SequenceError {}

/// Poll `STAT` until no command is in flight: neither `RAND_GENERATING` nor `RAND_RESEEDING` is
/// set (\[trm\]).
fn wait_until_idle(device: &mut impl RegisterAccess, poll_bound: u32) -> Result<(), SequenceError> {
    for _ in 0..poll_bound {
        let status = device.read(registers::STATUS_REGISTER);
        if status & STATUS_GENERATING == 0 && status & STATUS_RESEEDING == 0 {
            return Ok(());
        }
    }
    Err(SequenceError::Busy)
}

/// Bring the block up for polling: wait until no command is in flight, write
/// [`MODE_256_BIT_OUTPUT`], clear every documented bit of `ISTAT`, then [`reseed`].
///
/// \[netbsd\]'s `jh7110_trng_init` takes the same three steps (it clears `ISTAT` before writing
/// `MODE`; the two writes touch different registers, so the order between them does not matter),
/// and also writes the interrupt enables. \[openbsd\]'s `stfrng_attach` clears `ISTAT` and
/// reseeds, but writes its 256-bit setting to offset `0x0c`, which \[trm\] gives as `SMODE`, so
/// it never writes `MODE`. This crate leaves the interrupt enables alone, as a polling driver
/// does. The clocks and the reset come first, and are the caller's.
///
/// # Errors
///
/// [`SequenceError::Busy`] if a command in flight outlasts `poll_bound` polls,
/// [`SequenceError::ReseedTimedOut`] if the reseed does, and [`SequenceError::Lockup`] if the
/// reseed finishes with the lockup bit set.
pub fn bring_up(device: &mut impl RegisterAccess, poll_bound: u32) -> Result<(), SequenceError> {
    wait_until_idle(device, poll_bound)?;
    device.write(registers::MODE_REGISTER, MODE_256_BIT_OUTPUT);
    device.write(
        registers::INTERRUPT_STATUS_REGISTER,
        INTERRUPT_STATUS_DOCUMENTED_BITS_MASK,
    );
    reseed(device, poll_bound)
}

/// Ask for a reseed and wait until it is done, then acknowledge `SEED_DONE`.
///
/// It waits until no command is in flight, clears a `SEED_DONE` and an `LFSR_LOCKUP` left from
/// before, writes [`CONTROL_COMMAND_RESEED`], and polls until `STAT` shows no reseed and `ISTAT`
/// shows [`INTERRUPT_STATUS_SEED_DONE`]. It clears the lockup bit itself because whether a reseed
/// clears it has not been observed on a board. A lockup bit set in the finishing read is therefore
/// a new one, and is left latched.
///
/// # Errors
///
/// [`SequenceError::Busy`] if a command in flight outlasts `poll_bound` polls, writing nothing;
/// [`SequenceError::ReseedTimedOut`] if the reseed does; and [`SequenceError::Lockup`] if the
/// reseed finishes with the lockup bit set.
pub fn reseed(device: &mut impl RegisterAccess, poll_bound: u32) -> Result<(), SequenceError> {
    wait_until_idle(device, poll_bound)?;
    device.write(
        registers::INTERRUPT_STATUS_REGISTER,
        INTERRUPT_STATUS_SEED_DONE,
    );
    device.write(
        registers::INTERRUPT_STATUS_REGISTER,
        INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
    );
    device.write(registers::CONTROL_REGISTER, CONTROL_COMMAND_RESEED);
    for _ in 0..poll_bound {
        let status = device.read(registers::STATUS_REGISTER);
        let interrupt_status = device.read(registers::INTERRUPT_STATUS_REGISTER);
        if status & STATUS_RESEEDING == 0 && interrupt_status & INTERRUPT_STATUS_SEED_DONE != 0 {
            device.write(
                registers::INTERRUPT_STATUS_REGISTER,
                INTERRUPT_STATUS_SEED_DONE,
            );
            if interrupt_status & INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP != 0 {
                return Err(SequenceError::Lockup);
            }
            return Ok(());
        }
    }
    Err(SequenceError::ReseedTimedOut)
}

/// The eight `RAND` offsets, word 0 first.
const RANDOM_NUMBER_REGISTERS: [u32; 8] = [
    registers::RANDOM_NUMBER_0_REGISTER,
    registers::RANDOM_NUMBER_1_REGISTER,
    registers::RANDOM_NUMBER_2_REGISTER,
    registers::RANDOM_NUMBER_3_REGISTER,
    registers::RANDOM_NUMBER_4_REGISTER,
    registers::RANDOM_NUMBER_5_REGISTER,
    registers::RANDOM_NUMBER_6_REGISTER,
    registers::RANDOM_NUMBER_7_REGISTER,
];

/// One generation: 32 bytes, or the reason there are none. It does not retry.
///
/// It waits until no command is in flight, clears a `RAND_RDY` left from before, writes
/// [`CONTROL_COMMAND_GENERATE`], and polls `STAT` and `ISTAT` through [`generation_outcome`]
/// while the answer is `NotReady`. On `Ready` it reads the eight `RAND` words and only then
/// acknowledges `RAND_RDY`. On `Lockup` it acknowledges the lockup bit, which \[trm\] marks
/// write-1-to-clear (\[netbsd\]'s interrupt handler writes back every bit it saw). The caller
/// reseeds next, and [`reseed`] reports a lockup that comes back.
///
/// A caller that retries reseeds after [`SequenceError::Lockup`] or [`SequenceError::Unseeded`],
/// and bounds the retries; `examples/polling_driver.rs` does.
///
/// # Errors
///
/// [`SequenceError::Busy`] if a command in flight outlasts `poll_bound` polls, writing nothing;
/// [`SequenceError::GenerationTimedOut`] if the generation does; and `Lockup`, `Unseeded` or
/// `WrongOutputWidth` for the [`GenerationOutcome`] of the same name.
pub fn generate(
    device: &mut impl RegisterAccess,
    poll_bound: u32,
) -> Result<[u8; 32], SequenceError> {
    wait_until_idle(device, poll_bound)?;
    device.write(
        registers::INTERRUPT_STATUS_REGISTER,
        INTERRUPT_STATUS_RANDOM_NUMBER_READY,
    );
    device.write(registers::CONTROL_REGISTER, CONTROL_COMMAND_GENERATE);
    for _ in 0..poll_bound {
        let status = Status::from_bits(device.read(registers::STATUS_REGISTER));
        let interrupt_status =
            InterruptStatus::from_bits(device.read(registers::INTERRUPT_STATUS_REGISTER));
        match generation_outcome(status, interrupt_status, [0; 8]) {
            GenerationOutcome::NotReady => {}
            GenerationOutcome::Ready(_) => {
                let mut random_numbers = [0u32; 8];
                for (word, offset) in random_numbers.iter_mut().zip(RANDOM_NUMBER_REGISTERS) {
                    *word = device.read(offset);
                }
                device.write(
                    registers::INTERRUPT_STATUS_REGISTER,
                    INTERRUPT_STATUS_RANDOM_NUMBER_READY,
                );
                return Ok(output_bytes(random_numbers));
            }
            GenerationOutcome::Lockup => {
                device.write(
                    registers::INTERRUPT_STATUS_REGISTER,
                    INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
                );
                return Err(SequenceError::Lockup);
            }
            GenerationOutcome::Unseeded => return Err(SequenceError::Unseeded),
            GenerationOutcome::WrongOutputWidth => return Err(SequenceError::WrongOutputWidth),
        }
    }
    Err(SequenceError::GenerationTimedOut)
}

#[cfg(test)]
mod tests;
