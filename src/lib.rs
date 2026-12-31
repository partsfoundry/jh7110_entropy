#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
//! The `StarFive` JH7110 true random number generator (TRNG), as pure logic: the register layout,
//! what each of the chip's two device trees calls the block, and the decision of whether a
//! generation succeeded, failed or is running.
//!
//! It never dereferences a pointer, so it is host-testable and Kani-reachable; the caller maps the
//! register window and does the volatile reads, through [`sequence::RegisterAccess`], over which
//! [`sequence`] runs the bring-up and generation. `ISTAT.RAND_RDY` counts only when `STAT.SEEDED` is
//! set (NetBSD's rule), and `ISTAT.LFSR_LOCKUP`, the one hardware fault signal, is
//! [`GenerationOutcome::Lockup`]. The README's "Hardware evidence" section says which commit ran on a
//! board and what it established; the quality of the randomness is unmeasured.

//! # Sources
//!
//! The bracketed labels in the documentation below name these:
//!
//! - \[trm\]: the *JH7110 Technical Reference Manual*, Preliminary V2 (2023-04-24), "TRNG > Control
//!   Registers": the register map and every field this crate names. Each register offset and bit
//!   position here is the manual's. It also settles that `ISTAT` is write-1-to-clear, that zero
//!   disables `AUTO_RQSTS` and `AUTO_AGE`, and what each `STAT` field means.
//! - \[netbsd\]: NetBSD's `sys/arch/riscv/starfive/jh7110_trng.c`, revision 1.2 (BSD-2-Clause):
//!   agrees with \[trm\] on every offset and bit it defines, and is the bring-up and the gate on
//!   `STAT.SEEDED` this crate follows.
//! - \[openbsd\]: OpenBSD's `sys/arch/riscv64/dev/stfrng.c`, revision 1.1 (Internet Systems
//!   Consortium (ISC) license): a polling driver and a cross-check. It reseeds on
//!   `ISTAT.LFSR_LOCKUP` as this crate does. It defines its `RNG_MODE` at `0x0c`, which \[trm\]
//!   and \[netbsd\] both call `SMODE`; this crate keeps the manual's `MODE` at `0x08`.
//! - \[binding\]: the device tree binding `starfive,jh7110-trng.yaml` (GPL-2.0-only OR
//!   BSD-2-Clause): the compatible string, the `reg` window, two clocks, one reset and one
//!   interrupt. \[netbsd\] and \[openbsd\] match the same compatible string.

//! # The two device trees
//!
//! The upstream device tree binding describes the block as `compatible = "starfive,jh7110-trng"` ([`COMPATIBLE_MAINLINE`]).
//! The vendor U-Boot's control tree, which a `VisionFive 2` boots with, spells the same block
//! `"starfive,trng"` ([`COMPATIBLE_VENDOR`]) at the same window (`0x1600_C000`, `0x4000` bytes)
//! with the same interrupt (30), and marks it `status = "disabled"` because U-Boot has no driver
//! for it. [`COMPATIBLES`] lists both in the order to try them. A caller walks its own tree for a
//! node carrying one of them, decodes `interrupts` with [`interrupt_line`] and `status` with
//! [`is_status_okay`], and keeps what it needs, with the clocks and reset the node also names.

//! # Examples
//!
//! ```
//! use jh7110_entropy::{
//!     GenerationOutcome, InterruptStatus, Status, generation_outcome,
//!     INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP, INTERRUPT_STATUS_RANDOM_NUMBER_READY,
//!     STATUS_256_BIT_OUTPUT, STATUS_GENERATING, STATUS_SEEDED,
//! };
//!
//! // A seeded core in 256-bit mode, the state a bring-up leaves it in.
//! let idle = Status::from_bits(STATUS_SEEDED | STATUS_256_BIT_OUTPUT);
//! let ready = InterruptStatus::from_bits(INTERRUPT_STATUS_RANDOM_NUMBER_READY);
//!
//! // Seeded, but the generation has not finished.
//! let nothing = InterruptStatus::from_bits(0);
//! assert!(matches!(generation_outcome(idle, nothing, [0; 8]), GenerationOutcome::NotReady));
//!
//! // The eight output words assemble little-endian, word 0 first.
//! let random_numbers = [0x0403_0201, 0x0807_0605, 0, 0, 0, 0, 0, 0];
//! match generation_outcome(idle, ready, random_numbers) {
//!     GenerationOutcome::Ready(bytes) => assert_eq!(&bytes[..8], &[1, 2, 3, 4, 5, 6, 7, 8]),
//!     other => panic!("expected Ready, got {other:?}"),
//! }
//!
//! // A latched RAND_RDY on a core never seeded is not an answer, and a fault beats a stale one.
//! let unseeded = Status::from_bits(0);
//! assert!(matches!(generation_outcome(unseeded, ready, random_numbers), GenerationOutcome::Unseeded));
//! let both = InterruptStatus::from_bits(
//!     INTERRUPT_STATUS_RANDOM_NUMBER_READY | INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
//! );
//! assert!(matches!(generation_outcome(idle, both, [0; 8]), GenerationOutcome::Lockup));
//!
//! // A 128-bit answer fills only four words, so it is refused rather than padded to 32 bytes.
//! let narrow = Status::from_bits(STATUS_SEEDED);
//! assert!(matches!(generation_outcome(narrow, ready, random_numbers), GenerationOutcome::WrongOutputWidth));
//!
//! // While a generation is still in flight the words may be mid-rewrite, whatever ISTAT says.
//! let busy = Status::from_bits(STATUS_SEEDED | STATUS_256_BIT_OUTPUT | STATUS_GENERATING);
//! assert!(matches!(generation_outcome(busy, ready, random_numbers), GenerationOutcome::NotReady));
//! ```

/// Register byte offsets from the device's base, from \[trm\]'s register memory map (\[netbsd\]
/// agrees on each one it defines). `RAND0..RAND7` (here `RANDOM_NUMBER_0_REGISTER..RANDOM_NUMBER_7_REGISTER`) are the eight 32-bit words a completed generation leaves behind;
/// [`output_bytes`] is the order they combine in.
pub mod registers {
    /// Command register: write [`super::CONTROL_COMMAND_GENERATE`] or [`super::CONTROL_COMMAND_RESEED`].
    #[doc(alias = "JH7110_TRNG_CTRL")]
    #[doc(alias = "CTRL")]
    pub const CONTROL_REGISTER: u32 = 0x00;
    /// Status register: read-only, [`super::STATUS_SEEDED`] / `RAND_GENERATING` /
    /// [`super::STATUS_RESEEDING`].
    #[doc(alias = "STAT")]
    pub const STATUS_REGISTER: u32 = 0x04;
    /// Output width mode: [`super::MODE_256_BIT_OUTPUT`] selects a 256-bit rather than a 128-bit `RAND`
    /// answer.
    ///
    /// **A driver that never writes this register does not get 32 usable bytes.** The width after
    /// reset is a build-time parameter (\[trm\]'s `FEATURES.MAX_RAND_LENGTH` and
    /// `BUILD_CONFIG.PRNG_LEN_AFTER_RST`), and in 128-bit mode only `RAND0..RAND3` carry the
    /// answer (\[trm\]: `R256` clear means a 128-bit maximum).
    /// `STAT.R256` ([`super::STATUS_256_BIT_OUTPUT`]) reports the current width, and \[netbsd\]
    /// writes `MODE.R256` during bring-up.
    #[doc(alias = "MODE")]
    pub const MODE_REGISTER: u32 = 0x08;
    /// Status-mode register: `MISSION_MODE`, `NONCE_MODE` and `MAX_REJECTS` per \[trm\].
    /// \[netbsd\] never writes it, so this crate names the offset and
    /// [`super::STATUS_MODE_MISSION_MODE`] without proposing a write. (\[openbsd\] writes its
    /// `RNG_MODE_R256`, bit 3, at this offset; \[trm\] places `R256` in `MODE` at `0x08`, and bit 3
    /// of `SMODE` is not a field.)
    #[doc(alias = "SMODE")]
    pub const STATUS_MODE_REGISTER: u32 = 0x0C;
    /// Interrupt enable: the four `super::INTERRUPT_ENABLE_*` contribution bits plus [`super::INTERRUPT_ENABLE_GLOBAL`].
    /// **Enabling a contribution here is about the interrupt request (IRQ) pin, not about whether [`INTERRUPT_STATUS_REGISTER`] latches**;
    /// see [`super::INTERRUPT_STATUS_DOCUMENTED_BITS_MASK`].
    #[doc(alias = "JH7110_TRNG_IENABLE")]
    #[doc(alias = "IE")]
    pub const INTERRUPT_ENABLE_REGISTER: u32 = 0x10;
    /// Interrupt status, and **\[trm\]'s register map marks it `R/W1C`**: a bit is acknowledged by
    /// writing a one to it, as \[netbsd\] and \[openbsd\] both do. A driver that only ever reads
    /// this register sees `RAND_RDY` stay set forever after the first generation.
    #[doc(alias = "JH7110_TRNG_ISTATUS")]
    #[doc(alias = "ISTAT")]
    pub const INTERRUPT_STATUS_REGISTER: u32 = 0x14;
    /// Read-only fields fixed when the block was built: `MISSION_MODE_RESET_STATE`,
    /// `RAND_SEED_AVAIL` and `MAX_RAND_LENGTH` \[trm\], decoded by the `super::FEATURES_*`
    /// constants. Named so a bench session can dump and decode it; nothing here reads it.
    #[doc(alias = "FEATURES")]
    pub const FEATURES_REGISTER: u32 = 0x1C;
    /// The eight output words. Populated once `ISTAT.RAND_RDY` is set. See [`RANDOM_NUMBER_1_REGISTER`]..[`RANDOM_NUMBER_7_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA0")]
    #[doc(alias = "RAND0")]
    pub const RANDOM_NUMBER_0_REGISTER: u32 = 0x20;
    /// See [`RANDOM_NUMBER_0_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA1")]
    #[doc(alias = "RAND1")]
    pub const RANDOM_NUMBER_1_REGISTER: u32 = 0x24;
    /// See [`RANDOM_NUMBER_0_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA2")]
    #[doc(alias = "RAND2")]
    pub const RANDOM_NUMBER_2_REGISTER: u32 = 0x28;
    /// See [`RANDOM_NUMBER_0_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA3")]
    #[doc(alias = "RAND3")]
    pub const RANDOM_NUMBER_3_REGISTER: u32 = 0x2C;
    /// See [`RANDOM_NUMBER_0_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA4")]
    #[doc(alias = "RAND4")]
    pub const RANDOM_NUMBER_4_REGISTER: u32 = 0x30;
    /// See [`RANDOM_NUMBER_0_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA5")]
    #[doc(alias = "RAND5")]
    pub const RANDOM_NUMBER_5_REGISTER: u32 = 0x34;
    /// See [`RANDOM_NUMBER_0_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA6")]
    #[doc(alias = "RAND6")]
    pub const RANDOM_NUMBER_6_REGISTER: u32 = 0x38;
    /// See [`RANDOM_NUMBER_0_REGISTER`].
    #[doc(alias = "JH7110_TRNG_DATA7")]
    #[doc(alias = "RAND7")]
    pub const RANDOM_NUMBER_7_REGISTER: u32 = 0x3C;
    /// The eight seed words. The host writes a seed of its own choosing here for a nonce reseed,
    /// and \[trm\] says the test modes also read internal state through them. This crate never
    /// seeds by nonce (it asks the ring oscillator for a random reseed instead), so these are
    /// offsets only.
    #[doc(alias = "SEED0")]
    pub const SEED_0_REGISTER: u32 = 0x40;
    /// See [`SEED_0_REGISTER`].
    #[doc(alias = "SEED1")]
    pub const SEED_1_REGISTER: u32 = 0x44;
    /// See [`SEED_0_REGISTER`].
    #[doc(alias = "SEED2")]
    pub const SEED_2_REGISTER: u32 = 0x48;
    /// See [`SEED_0_REGISTER`].
    #[doc(alias = "SEED3")]
    pub const SEED_3_REGISTER: u32 = 0x4C;
    /// See [`SEED_0_REGISTER`].
    #[doc(alias = "SEED4")]
    pub const SEED_4_REGISTER: u32 = 0x50;
    /// See [`SEED_0_REGISTER`].
    #[doc(alias = "SEED5")]
    pub const SEED_5_REGISTER: u32 = 0x54;
    /// See [`SEED_0_REGISTER`].
    #[doc(alias = "SEED6")]
    pub const SEED_6_REGISTER: u32 = 0x58;
    /// See [`SEED_0_REGISTER`]. The set runs `SEED0`..`SEED7` at `0x40`..`0x5C`.
    #[doc(alias = "SEED7")]
    pub const SEED_7_REGISTER: u32 = 0x5C;
    /// Auto-reseed request-count threshold, and **zero is what disables it**: per \[trm\], a
    /// `RQSTS` field of 0 turns the `AUTO_RQSTS` alarm off, and any other value is what the
    /// block's internal countdown starts from. Neither \[netbsd\] nor \[openbsd\] writes it, and
    /// this crate's bring-up does not either; a driver that wants the alarm off whatever the
    /// firmware left writes 0 here.
    #[doc(alias = "AUTO_RQSTS")]
    pub const AUTOMATIC_RESEED_REQUESTS_REGISTER: u32 = 0x60;
    /// Auto-reseed age (time) threshold. Same shape as [`AUTOMATIC_RESEED_REQUESTS_REGISTER`]: 0 disables the `AUTO_AGE`
    /// alarm (\[trm\]).
    #[doc(alias = "AUTO_AGE")]
    pub const AUTOMATIC_RESEED_AGE_REGISTER: u32 = 0x64;
    /// Read-only fields describing how the block was configured when built \[trm\] (the register
    /// \[trm\] itself calls `BUILD_CONFIG`), decoded by the `super::BUILD_CONFIGURATION_*`
    /// constants. The highest offset the register map defines, which is
    /// why one 4 KiB page covers this device with room to spare.
    #[doc(alias = "JH7110_TRNG_BCONF")]
    #[doc(alias = "BUILD_CONFIG")]
    #[doc(alias = "BUILD_CONFIGURATION")]
    pub const BUILD_CONFIGURATION_REGISTER: u32 = 0x68;
}

/// `CTRL`: execute a no-operation (NOP) command, which \[trm\] lists as `CMD` value 0. Named for
/// completeness rather than used, since \[netbsd\] and \[openbsd\] both skip it.
#[doc(alias = "JH7110_TRNG_CTRL_NOP")]
pub const CONTROL_COMMAND_NONE: u32 = 0x0;
/// `CTRL`: ask the device for a fresh random number (\[trm\]'s `CMD` value 1), 256-bit or 128-bit
/// according to [`MODE_256_BIT_OUTPUT`].
#[doc(alias = "JH7110_TRNG_CTRL_RANDOMIZE")]
#[doc(alias = "RNG_CTRL_RANDOMIZE")]
pub const CONTROL_COMMAND_GENERATE: u32 = 0x1;
/// `CTRL`: force a reseed from the ring oscillator (\[trm\]'s `CMD` value 2). A driver issues this
/// once at init and again on every [`GenerationOutcome::Lockup`], as \[openbsd\] does.
#[doc(alias = "JH7110_TRNG_CTRL_RANDOM_RESEED")]
#[doc(alias = "RNG_CTRL_RESEED")]
pub const CONTROL_COMMAND_RESEED: u32 = 0x2;
/// `CTRL`: reseed from the host-written `SEED0..SEED7` words instead of from the ring oscillator
/// (\[trm\]'s `CMD` value 3). **Named so it is visibly not used**: a
/// nonce reseed makes the output a function of bytes the host chose, which is the opposite of what
/// an entropy source is for, and nothing in this tree should reach for it.
#[doc(alias = "JH7110_TRNG_CTRL_NONCE_RESEED")]
pub const CONTROL_COMMAND_NONCE_RESEED: u32 = 0x3;

/// `MODE` bit 3: select a 256-bit `RAND0..RAND7` answer rather than a 128-bit `RAND0..RAND3` one.
///
/// **A bring-up that does not set this may be assembling 32 bytes out of a 16-byte answer.** The
/// width after reset is a build-time parameter of the silicon (\[trm\]'s
/// `BUILD_CONFIG.PRNG_LEN_AFTER_RST`), so it cannot be assumed either way from documentation;
/// [`STATUS_256_BIT_OUTPUT`] is how a driver finds out what it actually got.
#[doc(alias = "R256")]
pub const MODE_256_BIT_OUTPUT: u32 = 1 << 3;

/// `SMODE` bit 8: mission mode (1) rather than test mode (0). In test mode \[trm\] lets the host
/// see the generator's internal state, which is not a mode an entropy source should serve
/// from. \[netbsd\] does not write this bit, so this crate names it and leaves the reset value
/// alone; [`STATUS_MISSION_MODE`] reports which mode the block is in.
#[doc(alias = "MISSION_MODE")]
pub const STATUS_MODE_MISSION_MODE: u32 = 1 << 8;

/// `STAT` bit 2: nonce mode is enabled, reflecting `SMODE.NONCE_MODE`.
#[doc(alias = "NONCE_MODE")]
pub const STATUS_NONCE_MODE: u32 = 1 << 2;
/// `STAT` bit 3: the `RAND` register set is currently 256 bits wide, reflecting [`MODE_256_BIT_OUTPUT`].
/// [`generation_outcome`] answers [`GenerationOutcome::WrongOutputWidth`] while it is clear.
#[doc(alias = "R256")]
pub const STATUS_256_BIT_OUTPUT: u32 = 1 << 3;
/// `STAT` bit 8: the block is in mission mode, reflecting [`STATUS_MODE_MISSION_MODE`].
#[doc(alias = "MISSION_MODE")]
pub const STATUS_MISSION_MODE: u32 = 1 << 8;
/// `STAT` bit 9: the device has been seeded at least once and may be asked to generate.
#[doc(alias = "SEEDED")]
pub const STATUS_SEEDED: u32 = 1 << 9;
/// `STAT` bit 27: there is an unacknowledged service request \[trm\].
#[doc(alias = "SRVC_RQST")]
pub const STATUS_SERVICE_REQUEST: u32 = 1 << 27;
/// `STAT` bit 30: a generation is in flight (\[trm\]'s `RAND_GENERATING`). [`sequence`] polls
/// this (and [`STATUS_RESEEDING`]) clear before issuing a new command, so two commands are never in flight at
/// once. [`generation_outcome`] answers [`GenerationOutcome::NotReady`] while it is set, because
/// the `RAND` words may be mid-rewrite.
#[doc(alias = "RAND_GENERATING")]
pub const STATUS_GENERATING: u32 = 1 << 30;
/// `STAT` bit 31, `RAND_RESEEDING` in \[trm\]: a reseed is in progress. This is not the opposite of [`STATUS_SEEDED`], which records only that the device
/// has been seeded at least once. [`generation_outcome`] answers [`GenerationOutcome::NotReady`]
/// while it is set.
#[doc(alias = "RAND_RESEEDING")]
pub const STATUS_RESEEDING: u32 = 1 << 31;

/// `IE` bit 0: include `RAND_RDY` in the interrupt the block drives.
#[doc(alias = "RAND_RDY_EN")]
pub const INTERRUPT_ENABLE_RANDOM_NUMBER_READY: u32 = 1 << 0;
/// `IE` bit 1: include `SEED_DONE`.
#[doc(alias = "SEED_DONE_EN")]
pub const INTERRUPT_ENABLE_SEED_DONE: u32 = 1 << 1;
/// `IE` bit 2: include `AGE_ALARM`.
#[doc(alias = "AGE_ALARM_EN")]
pub const INTERRUPT_ENABLE_AGE_ALARM: u32 = 1 << 2;
/// `IE` bit 3: include `RQST_ALARM`.
#[doc(alias = "RQST_ALARM_EN")]
pub const INTERRUPT_ENABLE_REQUEST_ALARM: u32 = 1 << 3;
/// `IE` bit 4: include `LFSR_LOCKUP`.
#[doc(alias = "LFSR_LOCKUP_EN")]
pub const INTERRUPT_ENABLE_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP: u32 = 1 << 4;
/// `IE` bit 31: the global interrupt enable.
///
/// **The `IE_*` bits gate the IRQ pin, not [`registers::INTERRUPT_STATUS_REGISTER`]**, so a polling driver may leave this
/// register at zero. \[trm\]'s wording ("interrupt **and/or status** contributions") is not
/// decisive; a reseed and a generation both showed up by polling `ISTAT`
/// with `IE` never written, on a `VisionFive 2` (the README's "Hardware evidence" section says what ran). The completion interrupt needs this
/// bit plus the contribution bits, at Platform-Level Interrupt Controller (PLIC) line 30 (\[binding\]'s `interrupts = <30>`); a polling
/// driver needs none of them.
#[doc(alias = "GLBL_EN")]
pub const INTERRUPT_ENABLE_GLOBAL: u32 = 1 << 31;

/// `ISTAT` bit 0: a generation completed and `RAND0..RAND7` hold a fresh answer.
#[doc(alias = "RAND_RDY")]
pub const INTERRUPT_STATUS_RANDOM_NUMBER_READY: u32 = 1 << 0;
/// `ISTAT` bit 1: a reseed completed.
#[doc(alias = "SEED_DONE")]
pub const INTERRUPT_STATUS_SEED_DONE: u32 = 1 << 1;
/// `ISTAT` bit 2: the auto-reseed **age** alarm, a reminder that `AUTO_AGE` counted down to zero
/// and the seed is stale \[trm\], \[netbsd\].
///
/// Named because a bit with no name leaves a status word undecodable. [`generation_outcome`] does not act on it, and a bring-up that writes 0 to
/// [`registers::AUTOMATIC_RESEED_AGE_REGISTER`] never raises it.
#[doc(alias = "AGE_ALARM")]
#[doc(alias = "JH7110_TRNG_ISTATUS_AGE_ALARM")]
pub const INTERRUPT_STATUS_AGE_ALARM: u32 = 1 << 2;
/// `ISTAT` bit 3: the auto-reseed **request-count** alarm, the `AUTO_RQSTS` counterpart of
/// [`INTERRUPT_STATUS_AGE_ALARM`] \[trm\], \[netbsd\] (which calls it `RQST_LOCKUP`). Same status:
/// named, not acted on, and disabled by a bring-up that writes 0 to
/// [`registers::AUTOMATIC_RESEED_REQUESTS_REGISTER`].
#[doc(alias = "RQST_ALARM")]
#[doc(alias = "JH7110_TRNG_ISTATUS_RQST_LOCKUP")]
pub const INTERRUPT_STATUS_REQUEST_ALARM: u32 = 1 << 3;
/// `ISTAT` bit 4, `LFSR_LOCKUP` in \[trm\]: the hardware's own fault signal, a lockup of the
/// linear feedback shift register. \[openbsd\] treats this as "reseed and try again", never as "trust the
/// `RAND` registers anyway"; [`generation_outcome`] gives it priority over `RAND_RDY` in the same
/// snapshot for the same reason (a register file that says both "ready" and "faulted" at once
/// must not be read as an answer). This is the one hardware self-check the datasheet documents. It
/// is not a statistical health test over the bitstream, which the datasheet does not claim either.
/// This crate has no such test, and whether it needs one is open and not decided in this repository.
#[doc(alias = "LFSR_LOCKUP")]
pub const INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP: u32 = 1 << 4;

/// Every `ISTAT` bit this crate can name, for the write-1-to-clear that starts a bring-up.
///
/// The init clear discards whatever the block latched before this kernel ran (U-Boot, a previous
/// boot, a stale `RAND_RDY`). \[netbsd\] writes `~0`; this names the five documented bits instead,
/// so the constant says what it acknowledges and an undocumented bit shows up as a residue a
/// driver can report.
pub const INTERRUPT_STATUS_DOCUMENTED_BITS_MASK: u32 = INTERRUPT_STATUS_RANDOM_NUMBER_READY
    | INTERRUPT_STATUS_SEED_DONE
    | INTERRUPT_STATUS_AGE_ALARM
    | INTERRUPT_STATUS_REQUEST_ALARM
    | INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP;

/// `STAT` bits 16 to 18, `LAST_RESEED`: why the last reseed happened, or [`STATUS_LAST_RESEED_UNSEEDED`].
/// Shift a masked `STAT` right by [`STATUS_LAST_RESEED_SHIFT`] to read the field's value.
///
/// \[trm\]'s status figure places the field at bits 18:16, three bits, which hold the value 7 it
/// gives the unseeded state. Neither cited driver reads it, so it is decoded for a bench
/// dump and nothing here acts on it.
#[doc(alias = "LAST_RESEED")]
pub const STATUS_LAST_RESEED_MASK: u32 = 0b111 << STATUS_LAST_RESEED_SHIFT;
/// Where `STAT.LAST_RESEED` starts: see [`STATUS_LAST_RESEED_MASK`].
pub const STATUS_LAST_RESEED_SHIFT: u32 = 16;
/// The `STAT.LAST_RESEED` value \[trm\] gives as "unseeded (zeroized state)": the field reads 7
/// on a core that has not been seeded since it was zeroized.
pub const STATUS_LAST_RESEED_UNSEEDED: u32 = 0b111;

/// `FEATURES` bit 3, `MISSION_MODE_RESET_STATE` in \[trm\]: the block leaves reset in mission mode
/// (1) rather than test mode (0) \[trm\], as \[netbsd\] agrees. See [`STATUS_MISSION_MODE`] for the mode it is in now.
#[doc(alias = "MM_RESET_STATE")]
#[doc(alias = "MISSION_MODE_RESET_STATE")]
#[doc(alias = "JH7110_TRNG_FEATURES_MM_RESET_STATE")]
pub const FEATURES_MISSION_MODE_RESET_STATE: u32 = 1 << 3;
/// `FEATURES` bit 2, `RAND_SEED_AVAIL` in \[trm\]: the block was built with its ring-oscillator
/// entropy source present (1), as \[netbsd\] agrees.
#[doc(alias = "RAND_SEED_AVAIL")]
#[doc(alias = "JH7110_TRNG_FEATURES_RAND_SEED_AVAIL")]
pub const FEATURES_RANDOM_SEED_AVAILABLE: u32 = 1 << 2;
/// `FEATURES` bits 0 and 1: the widest answer the block was built to give, 128 bits (0) or 256
/// bits ([`FEATURES_WIDEST_OUTPUT_256_BIT`]), `MAX_RAND_LENGTH` in \[trm\], as \[netbsd\] agrees. A block built for 128 bits
/// cannot give the 32 bytes a [`GenerationOutcome::Ready`] carries, whatever a driver writes to
/// [`registers::MODE_REGISTER`].
#[doc(alias = "MAX_RAND_LENGTH")]
#[doc(alias = "JH7110_TRNG_FEATURES_MAX_RAND_LENGTH")]
pub const FEATURES_WIDEST_OUTPUT_MASK: u32 = 0b11;
/// The [`FEATURES_WIDEST_OUTPUT_MASK`] value for a block built to give 256 bits.
pub const FEATURES_WIDEST_OUTPUT_256_BIT: u32 = 0b01;

/// `BUILD_CONFIG` bit 5, `AUTO_RESEED_LOOPBACK` in \[trm\]: the block was built with the
/// automatic-reseed loopback present (1), as \[netbsd\] (which calls the register `BCONF`) agrees.
#[doc(alias = "AUTO_RESEED_LOOPBACK")]
#[doc(alias = "JH7110_TRNG_BCONF_AUTO_RESEED_LOOPBACK")]
pub const BUILD_CONFIGURATION_AUTOMATIC_RESEED_LOOPBACK: u32 = 1 << 5;
/// `BUILD_CONFIG` bit 4, `MODE_AFTER_RST` in \[trm\]: the block leaves reset in mission mode (1)
/// rather than test mode (0), as \[netbsd\] agrees.
#[doc(alias = "MODE_AFTER_RST")]
#[doc(alias = "JH7110_TRNG_BCONF_MODE_AFTER_RST")]
pub const BUILD_CONFIGURATION_MISSION_MODE_AFTER_RESET: u32 = 1 << 4;
/// `BUILD_CONFIG` bit 3, `PRNG_LEN_AFTER_RST`: the output width the block leaves reset with, 128
/// bits (0) or 256 bits (1) \[trm\]. A bring-up writes [`MODE_256_BIT_OUTPUT`] rather than
/// assuming it.
#[doc(alias = "PRNG_LEN_AFTER_RST")]
#[doc(alias = "JH7110_TRNG_BCONF_PRNG_LEN_AFTER_RST")]
pub const BUILD_CONFIGURATION_OUTPUT_WIDTH_AFTER_RESET: u32 = 1 << 3;
/// `BUILD_CONFIG` bit 2, `MAX_PRNG_LEN` in \[trm\]: the widest answer the block was built to give,
/// 128 bits (0) or 256 bits (1), as \[netbsd\] agrees.
#[doc(alias = "MAX_PRNG_LEN")]
#[doc(alias = "JH7110_TRNG_BCONF_MAX_PRNG_LEN")]
pub const BUILD_CONFIGURATION_WIDEST_OUTPUT_256_BIT: u32 = 1 << 2;

/// The device tree `compatible` string \[binding\] defines. `starfive,jh8100-trng` also lists this
/// as a fallback compatible (the `JH8100` reuses the same TRNG intellectual property (IP) block), which is out of scope: this
/// crate names the JH7110's own string only, never the fallback, so it says nothing about a `SoC`
/// it has no board for.
pub const COMPATIBLE_MAINLINE: &[u8] = b"starfive,jh7110-trng";

/// **The vendor U-Boot's spelling for the same device**, which the `VisionFive 2`'s control tree
/// uses.
///
/// Same window (`0x1600_C000`), interrupt and clocks, a different string: a stale fork, not
/// different silicon. Accepting it claims the [`registers`] layout, which is \[trm\]'s for the one
/// TRNG the JH7110 has. The node is in
/// `arch/riscv/dts/jh7110.dtsi` of `starfive-tech/u-boot` at `bfbdce9b86a2`. Its unit address is
/// written with an upper-case `C`, its `reg` uses two address cells and two size cells for the
/// same base and size, its `interrupts` names line 30, and its `status` is `disabled`.
pub const COMPATIBLE_VENDOR: &[u8] = b"starfive,trng";

/// Both spellings, in the order a caller should try them: the binding's first. A tree that carries
/// the standardized binding is describing itself in that language, and that is the one to
/// believe.
pub const COMPATIBLES: [&[u8]; 2] = [COMPATIBLE_MAINLINE, COMPATIBLE_VENDOR];

/// Decode a node's `interrupts` property to the PLIC line, \[binding\]'s single big-endian cell.
/// `None` when the property is shorter than one cell.
///
/// # Examples
///
/// ```
/// use jh7110_entropy::interrupt_line;
///
/// // The vendor tree's `interrupts = <30>`, one big-endian cell.
/// assert_eq!(interrupt_line(&[0, 0, 0, 30]), Some(30));
/// // A second cell, if a tree carries one, is not read.
/// assert_eq!(interrupt_line(&[0, 0, 0, 30, 0, 0, 0, 4]), Some(30));
/// // Shorter than one cell: no line.
/// assert_eq!(interrupt_line(&[0, 30]), None);
/// ```
#[must_use]
pub fn interrupt_line(value: &[u8]) -> Option<u32> {
    value
        .get(0..4)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_be_bytes)
}

/// Decode a node's `status` property: `true` when it is absent (`None`, since the device-tree
/// specification's default is `"okay"`) or spells `"okay"` or `"ok"`; `false` for `"disabled"`,
/// `"fail"`, `"fail-sss"` and every other value. `"ok"` is a legacy spelling of `"okay"` that trees
/// in the wild still carry, so it is accepted rather than read as a fourth kind of "no".
///
/// The value is a null (NUL) terminated string in the tree, so both the terminated and the unterminated
/// forms are matched rather than trimmed: a four-way `matches!` says exactly which byte strings
/// count, where a trim would have to decide what an empty or multi-string value means.
#[must_use]
pub fn is_status_okay(value: Option<&[u8]>) -> bool {
    value.is_none_or(|v| matches!(v, b"okay\0" | b"ok\0" | b"okay" | b"ok"))
}

/// One read of the status register, [`registers::STATUS_REGISTER`] (`STAT`).
///
/// Its own type, so a call to [`generation_outcome`] with the two status words swapped does not
/// compile. The bits are the `STATUS_*` constants, such as [`STATUS_SEEDED`].
///
/// # Examples
///
/// ```
/// use jh7110_entropy::{Status, STATUS_SEEDED};
///
/// let status = Status::from_bits(STATUS_SEEDED);
/// assert_eq!(status.bits() & STATUS_SEEDED, STATUS_SEEDED);
/// ```
///
/// The two words swapped do not compile:
///
/// ```compile_fail
/// use jh7110_entropy::{InterruptStatus, Status, generation_outcome};
///
/// let _ = generation_outcome(InterruptStatus::from_bits(0), Status::from_bits(0), [0; 8]);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(alias = "STAT")]
pub struct Status(u32);

impl Status {
    /// The status word as read from the register.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// The word, every bit as read.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// One read of the interrupt status register, [`registers::INTERRUPT_STATUS_REGISTER`] (`ISTAT`).
///
/// Its own type for the reason [`Status`] is. The bits are the `INTERRUPT_STATUS_*` constants,
/// such as [`INTERRUPT_STATUS_RANDOM_NUMBER_READY`].
///
/// # Examples
///
/// ```
/// use jh7110_entropy::{InterruptStatus, INTERRUPT_STATUS_RANDOM_NUMBER_READY};
///
/// let interrupt_status = InterruptStatus::from_bits(INTERRUPT_STATUS_RANDOM_NUMBER_READY);
/// assert_eq!(interrupt_status.bits(), INTERRUPT_STATUS_RANDOM_NUMBER_READY);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(alias = "ISTAT")]
pub struct InterruptStatus(u32);

impl InterruptStatus {
    /// The interrupt status word as read from the register.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// The word, every bit as read.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// The result of looking at one `ISTAT` snapshot (and the `RAND` words, if it looked ready).
///
/// Deliberately not `Result`: no variant is this crate's idea of an error. `NotReady` is the
/// expected answer on every poll but the last; `Lockup` is a real, documented hardware condition a
/// caller is expected to handle (retry after reseed), not a bug; `Unseeded` and `WrongOutputWidth`
/// each name the bring-up step a caller repeats before asking again.
///
/// **`Ready` carries the answer, so the enum is neither `Clone` nor `Copy`**, and its `Debug`
/// prints `Ready(..)` without the bytes: a copy nothing zeroes, or a log line, is not where they
/// go. Compare with `matches!`. The enum is `#[non_exhaustive]`; a wildcard arm is safe, because
/// only `Ready` carries bytes.
#[must_use]
#[non_exhaustive]
pub enum GenerationOutcome {
    /// A generation completed cleanly. The 32 bytes are `RAND0..RAND7`, little-endian, word 0
    /// first: see [`output_bytes`].
    Ready([u8; 32]),
    /// `ISTAT.LFSR_LOCKUP` was set: the hardware reported a fault \[trm\]. The caller should issue
    /// [`CONTROL_COMMAND_RESEED`] and retry, bounded: ask again a few times, then tell the truth.
    Lockup,
    /// `RAND_RDY` was clear, or `STAT` reported a generation ([`STATUS_GENERATING`]) or a reseed
    /// ([`STATUS_RESEEDING`]) in flight: still working, or not yet asked. While either is in flight
    /// the `RAND` words may be mid-rewrite, so a latched `RAND_RDY` beside one is not an answer.
    /// Not a failure on its own; a caller polls again, bounded by its own timeout (this crate does
    /// not impose one, because how long "too long" is is a fact about the real device's timing
    /// this crate cannot know without it).
    NotReady,
    /// **`STAT.SEEDED` was clear**, so whatever the `RAND` words hold did not come from a seeded
    /// pseudo-random number generator (PRNG) core and must not be served as randomness.
    ///
    /// This is \[netbsd\]'s gate: its poll path looks at `RAND_RDY` only when [`STATUS_SEEDED`] is
    /// set, reseeding otherwise. \[trm\]'s `STAT.LAST_RESEED` value `0x7`, "Unseeded (zeroized
    /// state)", shows the block can really be in this state. A caller reseeds and retries,
    /// bounded, rather than reading the words anyway.
    Unseeded,
    /// **`STAT.R256` ([`STATUS_256_BIT_OUTPUT`]) was clear**, so the block answers 128 bits: only
    /// `RAND0..RAND3` carry the answer, and serving all eight words would hand a caller 16 bytes
    /// the generation never wrote.
    ///
    /// The width after reset is a build-time parameter of the silicon, so a bring-up that never
    /// writes [`MODE_256_BIT_OUTPUT`] to [`registers::MODE_REGISTER`] may meet this on every
    /// generation. A caller writes that bit and asks for a new generation; polling again without
    /// the write cannot change the answer.
    #[doc(alias = "R256")]
    WrongOutputWidth,
}

impl core::fmt::Debug for GenerationOutcome {
    /// Prints the variant's name only; `Ready` prints as `Ready(..)`.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Ready(_) => "Ready(..)",
            Self::Lockup => "Lockup",
            Self::NotReady => "NotReady",
            Self::Unseeded => "Unseeded",
            Self::WrongOutputWidth => "WrongOutputWidth",
        })
    }
}

/// Decide what one `(STAT, ISTAT)` snapshot means, given the `RAND` words alongside it.
///
/// A pure decode: the same `(status, interrupt_status, random_numbers)` always decides the same [`GenerationOutcome`]. The
/// precedence is fault, then work in flight, then seeded, then width, then ready:
///
/// 1. A lockup beats everything, because a register file the hardware is re-seeding must not be
///    read as a clean answer.
/// 2. A generation or a reseed in flight ([`STATUS_GENERATING`], [`STATUS_RESEEDING`]) is
///    `NotReady`, because the words may be mid-rewrite, and because the other refusals tell a
///    caller to issue a command, which it must not do while one is in flight.
/// 3. `SEEDED` beats `RAND_RDY`, because `RAND_RDY` is a latched write-1-to-clear bit that can be
///    standing from before this driver ran, while `STAT.SEEDED` is live state; that is why
///    `status` is a parameter.
/// 4. A clear `STAT.R256` is `WrongOutputWidth`, because a 128-bit answer leaves four of the
///    eight words unwritten.
/// 5. Only then does `RAND_RDY` decide between `Ready` and `NotReady`.
pub fn generation_outcome(
    status: Status,
    interrupt_status: InterruptStatus,
    random_numbers: [u32; 8],
) -> GenerationOutcome {
    let status = status.bits();
    let interrupt_status = interrupt_status.bits();
    if interrupt_status & INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP != 0 {
        GenerationOutcome::Lockup
    } else if status & STATUS_GENERATING != 0 || status & STATUS_RESEEDING != 0 {
        GenerationOutcome::NotReady
    } else if status & STATUS_SEEDED == 0 {
        GenerationOutcome::Unseeded
    } else if status & STATUS_256_BIT_OUTPUT == 0 {
        GenerationOutcome::WrongOutputWidth
    } else if interrupt_status & INTERRUPT_STATUS_RANDOM_NUMBER_READY != 0 {
        GenerationOutcome::Ready(output_bytes(random_numbers))
    } else {
        GenerationOutcome::NotReady
    }
}

/// Lay the eight `RAND` words out as 32 bytes, little-endian, word 0 first: `RAND0`'s low byte is
/// byte 0. There is no cryptographic transform here: without a one-way function, any reshuffling
/// would change the bytes without adding unpredictability an attacker could not undo. Conditioning,
/// if a caller wants it, belongs to the caller's entropy pool. This is data movement, not
/// conditioning.
///
/// # Examples
///
/// ```
/// use jh7110_entropy::output_bytes;
///
/// let bytes = output_bytes([0x0403_0201, 0x0807_0605, 0, 0, 0, 0, 0, 0xffee_ddcc]);
/// assert_eq!(&bytes[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
/// assert_eq!(&bytes[28..], &[0xcc, 0xdd, 0xee, 0xff]);
/// ```
#[must_use]
pub fn output_bytes(random_numbers: [u32; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, word) in random_numbers.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// How many bytes fit in the one word [`Pool::take`] answers with: eight, the bytes of one `u64`.
pub const WORD_BYTES: usize = 8;

/// What one [`Pool::take`] served: how many bytes, and the bytes themselves as one little-endian
/// word, the first byte served in the low byte.
///
/// The bytes of `word` above `length_bytes` are zero, so a count below eight never reads as more
/// bytes than it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct TakenBytes {
    /// How many bytes were served: the count asked for, clamped to [`WORD_BYTES`].
    pub length_bytes: usize,
    /// The bytes served, little-endian, the first one in the low byte.
    pub word: u64,
}

/// The generator stopped answering: what [`Pool::refill`], [`Pool::take_into`] and [`Pool::take`]
/// return in place of the bytes asked for.
///
/// `source` is the generator's own error, which says why: a lockup it could not clear, an unseeded
/// core, the caller's own timeout. `served_length_bytes` says how far the request got first. For
/// `take_into` that many bytes at the front of the slice are random and the rest are as they were;
/// for `refill` and `take` it is what was drained from the pool before the generator refused.
///
/// ```
/// use jh7110_entropy::{Error, Pool};
///
/// let mut pool = Pool::new();
/// let mut out = [0u8; 4];
/// let error: Error<&str> = pool.take_into(&mut out, &mut || Err("the core locked up")).unwrap_err();
/// assert_eq!(error.served_length_bytes, 0);
/// assert_eq!(error.source, "the core locked up");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Error<E> {
    /// How many bytes the request served before the generator refused.
    pub served_length_bytes: usize,
    /// The generator's error.
    pub source: E,
}

impl<E> core::fmt::Display for Error<E> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            formatter,
            "the generator refused after {} bytes were served",
            self.served_length_bytes
        )
    }
}

impl<E: core::error::Error + 'static> core::error::Error for Error<E> {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// **The 32 bytes in hand, and how many are still ours to give**, testable here without a
/// register. [`take`](Pool::take) is handed a generator: a device poll in a driver, a counter in
/// the tests. `cursor` only moves forward, so no byte is served twice, and each byte is zeroed as
/// it leaves.
///
/// A `Pool` is neither `Clone` nor `Copy`, because a copy would serve the same bytes twice. Its
/// `Debug` output prints [`remaining_bytes`](Pool::remaining_bytes) and never the buffer, so a
/// diagnostic line cannot carry the bytes into a log. Dropping it zeroes the buffer, and
/// [`refill`](Pool::refill) zeroes the bytes it discards. Both zeroing stores go through
/// [`core::hint::black_box`] so the compiler keeps them; that is a best effort, not a guarantee,
/// because a guaranteed store needs a volatile write and this crate holds no `unsafe`. Copies the
/// generator's answer passed through on the way in are the caller's to clear.
///
/// # Examples
///
/// ```
/// # // A worker with a deadline, as in `take_returns_rather_than_spinning`: a `take` that stops
/// # // making progress spins, and a doctest that spins never fails, it keeps running.
/// # let (done, finished) = std::sync::mpsc::channel();
/// # std::thread::spawn(move || {
/// use jh7110_entropy::{Pool, TakenBytes};
///
/// // A device that answers with 32 bytes of 0xAB, forever.
/// let mut generate = || Ok::<_, &str>([0xab; 32]);
/// let mut pool = Pool::new();
/// assert_eq!(pool.take(4, &mut generate), Ok(TakenBytes { length_bytes: 4, word: 0xabab_abab }));
/// assert_eq!(pool.remaining_bytes(), 28);
///
/// // A device that never answers: the caller is told why, rather than spun on.
/// let mut dry = || Err("no answer within the poll bound");
/// let mut pool = Pool::new();
/// let error = pool.take(4, &mut dry).unwrap_err();
/// assert_eq!((error.served_length_bytes, error.source), (0, "no answer within the poll bound"));
/// # let _ = done.send(());
/// # });
/// # finished
/// #     .recv_timeout(std::time::Duration::from_secs(5))
/// #     .expect("the example panicked (see above), or take never returned");
/// ```
pub struct Pool {
    buffer: [u8; 32],
    cursor: usize,
    filled: usize,
}

impl Default for Pool {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for Pool {
    /// Prints [`remaining_bytes`](Pool::remaining_bytes) only: the buffer holds bytes still to be
    /// served, and a log line is not where they go.
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Pool")
            .field("remaining_bytes", &self.remaining_bytes())
            .finish_non_exhaustive()
    }
}

impl Drop for Pool {
    /// Zeroes the buffer, so the bytes still unserved do not outlive the pool in memory.
    fn drop(&mut self) {
        self.zero_buffer();
    }
}

impl Pool {
    /// An empty pool: the first [`take`](Pool::take) generates.
    #[must_use]
    pub const fn new() -> Self {
        Pool {
            buffer: [0; 32],
            cursor: 0,
            filled: 0,
        }
    }

    /// How many bytes the pool still holds: the number [`take_into`](Pool::take_into) serves
    /// before it next calls the generator.
    #[must_use]
    pub const fn remaining_bytes(&self) -> usize {
        self.filled - self.cursor
    }

    /// Fill from `generate`, discarding whatever was left.
    ///
    /// The bytes discarded are zeroed before the new ones are written over them.
    ///
    /// # Errors
    ///
    /// [`Error`], with `served_length_bytes` 0, when the generator refuses; the pool is then unchanged.
    /// The caller reports it rather than retries forever.
    ///
    /// ```
    /// use jh7110_entropy::Pool;
    ///
    /// let mut pool = Pool::new();
    /// assert!(pool.refill(&mut || Ok::<_, &str>([0xab; 32])).is_ok());
    /// assert_eq!(pool.remaining_bytes(), 32);
    ///
    /// // A generator that refuses leaves the pool as it was.
    /// assert!(pool.refill(&mut || Err("unseeded")).is_err());
    /// assert_eq!(pool.remaining_bytes(), 32);
    /// ```
    pub fn refill<E>(
        &mut self,
        generate: &mut impl FnMut() -> Result<[u8; 32], E>,
    ) -> Result<(), Error<E>> {
        let bytes = generate().map_err(|source| Error {
            served_length_bytes: 0,
            source,
        })?;
        self.zero_buffer();
        self.buffer = bytes;
        self.cursor = 0;
        self.filled = 32;
        Ok(())
    }

    /// Fill all of `out` with the pool's bytes, in order. Gathers across as many refills as `out`
    /// needs, so a request can straddle generations without the caller ever seeing the seam.
    ///
    /// Each byte is zeroed in the buffer as it is copied out, as [`take`](Pool::take) does, and the
    /// copy in `out` is the caller's to clear.
    ///
    /// # Errors
    ///
    /// [`Error`] when the generator refuses mid-gather. Its `served_length_bytes` bytes at the front of
    /// `out` are written, and the bytes past them are left as they were, never padded with zeros.
    ///
    /// ```
    /// # // On a worker with a deadline, as the `Pool` example is: a doctest that spins never fails.
    /// # let (done, finished) = std::sync::mpsc::channel();
    /// # std::thread::spawn(move || {
    /// use jh7110_entropy::Pool;
    ///
    /// // Forty bytes from a device that answers 32 at a time: two generations, no seam.
    /// let mut generate = || Ok::<_, &str>([0xab; 32]);
    /// let mut pool = Pool::new();
    /// let mut out = [0u8; 40];
    /// assert_eq!(pool.take_into(&mut out, &mut generate), Ok(()));
    /// assert_eq!(out, [0xab; 40]);
    /// assert_eq!(pool.remaining_bytes(), 24);
    /// # let _ = done.send(());
    /// # });
    /// # finished
    /// #     .recv_timeout(std::time::Duration::from_secs(5))
    /// #     .expect("the example panicked (see above), or take_into never returned");
    /// ```
    pub fn take_into<E>(
        &mut self,
        out: &mut [u8],
        generate: &mut impl FnMut() -> Result<[u8; 32], E>,
    ) -> Result<(), Error<E>> {
        let mut served = 0;
        while served < out.len() {
            if self.cursor == self.filled {
                self.refill(generate).map_err(|error| Error {
                    served_length_bytes: served,
                    source: error.source,
                })?;
            }
            let run = (out.len() - served).min(self.filled - self.cursor);
            let from = &mut self.buffer[self.cursor..self.cursor + run];
            out[served..served + run].copy_from_slice(from);
            from.fill(0);
            self.cursor += run;
            served += run;
        }
        Ok(())
    }

    /// Take `length_bytes` bytes, as a [`TakenBytes`]: [`take_into`](Pool::take_into) into an
    /// eight-byte array, read back as one little-endian word. It gathers across a refill boundary,
    /// as `take_into` does.
    ///
    /// **`length_bytes` is clamped to [`WORD_BYTES`]**, because the answer is one 64-bit word and
    /// there is nowhere to put a ninth byte.
    ///
    /// # Errors
    ///
    /// [`Error`] when the generator refuses mid-gather. The `served_length_bytes` bytes it drained from the
    /// pool are not returned: no caller gets a word with fewer bytes than it asked for.
    pub fn take<E>(
        &mut self,
        length_bytes: usize,
        generate: &mut impl FnMut() -> Result<[u8; 32], E>,
    ) -> Result<TakenBytes, Error<E>> {
        let mut bytes = [0u8; WORD_BYTES];
        let wanted = length_bytes.min(WORD_BYTES);
        self.take_into(&mut bytes[..wanted], generate)?;
        Ok(TakenBytes {
            length_bytes: wanted,
            word: u64::from_le_bytes(bytes),
        })
    }

    /// Zero every byte of the buffer, served or not. `black_box` keeps the compiler from dropping
    /// the stores as dead, which it may otherwise do before a drop or an overwrite.
    fn zero_buffer(&mut self) {
        self.buffer = [0; 32];
        core::hint::black_box(&mut self.buffer);
    }
}

pub mod sequence;

#[cfg(test)]
mod tests {
    use super::*;

    /// A seeded core in 256-bit mode with nothing in flight: the `STAT` a bring-up leaves.
    const IDLE: u32 = STATUS_SEEDED | STATUS_256_BIT_OUTPUT;

    /// `generation_outcome` over two bare words, as the tests have always called it.
    fn outcome(status: u32, interrupt_status: u32, random_numbers: [u32; 8]) -> GenerationOutcome {
        generation_outcome(
            Status::from_bits(status),
            InterruptStatus::from_bits(interrupt_status),
            random_numbers,
        )
    }

    #[test]
    fn debug_names_the_outcome_and_never_prints_the_bytes() {
        let ready = outcome(IDLE, INTERRUPT_STATUS_RANDOM_NUMBER_READY, [0x5a5a_5a5a; 8]);
        assert_eq!(std::format!("{ready:?}"), "Ready(..)");
        assert_eq!(std::format!("{:?}", GenerationOutcome::Lockup), "Lockup");
        assert_eq!(
            std::format!("{:?}", GenerationOutcome::NotReady),
            "NotReady"
        );
        assert_eq!(
            std::format!("{:?}", GenerationOutcome::Unseeded),
            "Unseeded"
        );
        assert_eq!(
            std::format!("{:?}", GenerationOutcome::WrongOutputWidth),
            "WrongOutputWidth"
        );
    }

    #[test]
    fn the_status_words_carry_their_bits_unchanged() {
        assert_eq!(Status::from_bits(0x8000_0201).bits(), 0x8000_0201);
        assert_eq!(InterruptStatus::from_bits(0x1f).bits(), 0x1f);
    }

    #[test]
    fn not_ready_when_neither_bit_is_set() {
        assert!(matches!(
            outcome(IDLE, 0, [0; 8]),
            GenerationOutcome::NotReady
        ));
        assert!(matches!(
            outcome(IDLE, INTERRUPT_STATUS_SEED_DONE, [0xffff_ffff; 8]),
            GenerationOutcome::NotReady
        ));
    }

    #[test]
    fn ready_assembles_little_endian_word_zero_first() {
        let random_numbers = [
            0x0403_0201,
            0x0807_0605,
            0x0c0b_0a09,
            0x100f_0e0d,
            0x1413_1211,
            0x1817_1615,
            0x1c1b_1a19,
            0x201f_1e1d,
        ];
        match outcome(IDLE, INTERRUPT_STATUS_RANDOM_NUMBER_READY, random_numbers) {
            GenerationOutcome::Ready(bytes) => {
                let expected: [u8; 32] = core::array::from_fn(|i| (i + 1) as u8);
                assert_eq!(bytes, expected);
            }
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn an_unseeded_core_is_not_read_as_an_answer() {
        // The failure this prevents: `RAND_RDY` is latched and write-1-to-clear, so it can be
        // standing from before this driver ran. Believing it on a core whose `STAT` says it was
        // never seeded is how a driver serves a register file nobody put entropy into.
        assert!(matches!(
            outcome(0, INTERRUPT_STATUS_RANDOM_NUMBER_READY, [0xffff_ffff; 8]),
            GenerationOutcome::Unseeded
        ));
        // ...and a fault still outranks it, because a reseeding register file is not a "just
        // reseed it" situation, it is one already in progress.
        assert!(matches!(
            outcome(
                0,
                INTERRUPT_STATUS_RANDOM_NUMBER_READY
                    | INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
                [0; 8]
            ),
            GenerationOutcome::Lockup
        ));
    }

    #[test]
    fn every_istat_bit_the_trm_names_is_in_the_acknowledge_mask() {
        // `INTERRUPT_STATUS_DOCUMENTED_BITS_MASK` is what a bring-up writes to clear the register. A bit named in this crate
        // but missing from the mask would be one the init clear silently leaves latched.
        for bit in [
            INTERRUPT_STATUS_RANDOM_NUMBER_READY,
            INTERRUPT_STATUS_SEED_DONE,
            INTERRUPT_STATUS_AGE_ALARM,
            INTERRUPT_STATUS_REQUEST_ALARM,
            INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
        ] {
            assert_eq!(
                INTERRUPT_STATUS_DOCUMENTED_BITS_MASK & bit,
                bit,
                "{bit:#x} is not acknowledged"
            );
        }
        // Bits 0..=4, which is every bit [trm] documents in this register.
        assert_eq!(INTERRUPT_STATUS_DOCUMENTED_BITS_MASK, 0b1_1111);
    }

    #[test]
    fn lockup_beats_ready_in_the_same_snapshot() {
        assert!(matches!(
            outcome(
                IDLE,
                INTERRUPT_STATUS_RANDOM_NUMBER_READY
                    | INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
                [0xffff_ffff; 8]
            ),
            GenerationOutcome::Lockup
        ));
    }

    #[test]
    fn lockup_alone_is_reported_even_with_no_rand_rdy() {
        assert!(matches!(
            outcome(
                IDLE,
                INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
                [0; 8]
            ),
            GenerationOutcome::Lockup
        ));
    }

    #[test]
    fn seed_done_alone_is_not_confused_with_rand_rdy() {
        // SEED_DONE (bit 1) and RAND_RDY (bit 0) are adjacent; a shift-by-one bug here would pass
        // every other test in this file and fail silently on real hardware after a reseed.
        assert!(matches!(
            outcome(IDLE, INTERRUPT_STATUS_SEED_DONE, [0; 8]),
            GenerationOutcome::NotReady
        ));
    }

    /// **A 128-bit answer is refused.** With `STAT.R256` clear only four words carry the
    /// generation, so a seeded, idle core with `RAND_RDY` set answers `WrongOutputWidth`, and so
    /// does one still waiting, because no amount of polling changes the width.
    #[test]
    fn a_128_bit_answer_is_refused() {
        for interrupt_status in [0, INTERRUPT_STATUS_RANDOM_NUMBER_READY] {
            assert!(matches!(
                outcome(STATUS_SEEDED, interrupt_status, [0xffff_ffff; 8]),
                GenerationOutcome::WrongOutputWidth
            ));
        }
        // A lockup still outranks it, and an unseeded core is still Unseeded first.
        assert!(matches!(
            outcome(
                STATUS_SEEDED,
                INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
                [0; 8]
            ),
            GenerationOutcome::Lockup
        ));
        assert!(matches!(
            outcome(0, INTERRUPT_STATUS_RANDOM_NUMBER_READY, [0; 8]),
            GenerationOutcome::Unseeded
        ));
    }

    /// **Work in flight is `NotReady`, whatever `ISTAT` says.** A `RAND_RDY` latched from the last
    /// generation beside a new generation or a reseed in flight is not an answer: the words may be
    /// mid-rewrite.
    #[test]
    fn a_generation_or_reseed_in_flight_is_not_ready() {
        for in_flight in [
            STATUS_GENERATING,
            STATUS_RESEEDING,
            STATUS_GENERATING | STATUS_RESEEDING,
        ] {
            for status in [IDLE | in_flight, in_flight, STATUS_SEEDED | in_flight] {
                assert!(
                    matches!(
                        outcome(
                            status,
                            INTERRUPT_STATUS_RANDOM_NUMBER_READY,
                            [0xffff_ffff; 8]
                        ),
                        GenerationOutcome::NotReady
                    ),
                    "STAT {status:#010x}"
                );
            }
        }
        // A lockup is still reported while a reseed runs.
        assert!(matches!(
            outcome(
                IDLE | STATUS_RESEEDING,
                INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
                [0; 8]
            ),
            GenerationOutcome::Lockup
        ));
    }

    /// `status` decoding, at the four values a tree can carry, one it cannot, and the absent
    /// property. This is a three-line function guarding a fact a bench session will read off the
    /// boot tour, and the failure it would cause is the expensive kind: a `status` misread as okay
    /// turns "the firmware never ungated this device's clocks" into an unexplained window of zeros.
    #[test]
    fn status_is_decoded_the_way_the_specification_defines_it() {
        assert!(is_status_okay(None));
        assert!(is_status_okay(Some(b"okay\0")));
        assert!(is_status_okay(Some(b"ok\0")));
        assert!(is_status_okay(Some(b"okay")));
        assert!(is_status_okay(Some(b"ok")));
        assert!(!is_status_okay(Some(b"disabled\0")));
        assert!(!is_status_okay(Some(b"fail\0")));
        assert!(!is_status_okay(Some(b"")));
    }

    /// `interrupts` is one big-endian cell; a short property names no line, and a longer one
    /// is read from its first cell only.
    #[test]
    fn the_interrupt_is_the_first_big_endian_cell() {
        assert_eq!(interrupt_line(&[0, 0, 0, 30]), Some(30));
        assert_eq!(
            interrupt_line(&[0, 0, 1, 2, 0xff, 0xff, 0xff, 0xff]),
            Some(0x102)
        );
        assert_eq!(interrupt_line(&[0, 0, 30]), None);
        assert_eq!(interrupt_line(&[]), None);
    }

    /// The binding's spelling is tried first, and the two spellings are the two trees' own.
    #[test]
    fn both_trees_spellings_in_binding_first_order() {
        assert_eq!(
            COMPATIBLES,
            [&b"starfive,jh7110-trng"[..], &b"starfive,trng"[..]]
        );
    }

    /// **No byte is ever served twice**, across as many refills as it takes to drain several
    /// generations. The generator hands out a distinct byte per call, so a cursor that wrapped
    /// instead of refilling, or a refill that did not reset the cursor, shows up as a repeat.
    #[test]
    fn no_byte_is_served_twice_across_refills() {
        let seen = within_a_deadline(|| {
            let mut next = 1u8;
            let mut generate = || {
                let block = core::array::from_fn(|i| next.wrapping_add(i as u8));
                next = next.wrapping_add(32);
                Ok::<_, &str>(block)
            };
            let mut pool = Pool::new();
            let mut seen = [0u32; 256];
            // 40 draws of 8 bytes is 320 bytes, ten generations, so the seam is crossed nine times.
            for _ in 0..40 {
                let taken = pool.take(8, &mut generate).unwrap();
                assert_eq!(taken.length_bytes, 8);
                for b in taken.word.to_le_bytes() {
                    seen[b as usize] += 1;
                }
            }
            seen
        });
        // The generator's byte stream is 1, 2, 3, ... wrapping, so 320 bytes visits every value
        // once or twice and never three times; a repeat from the pool would push one to three.
        for (value, &count) in seen.iter().enumerate() {
            assert!(count <= 2, "byte {value} came back {count} times");
        }
    }

    /// **A request that straddles a generation gets all of its bytes**, in order, with the seam
    /// invisible: the last four of one block and the first four of the next.
    #[test]
    fn a_request_straddles_the_seam_without_losing_bytes() {
        within_a_deadline(|| {
            let mut which = 0u8;
            let mut generate = || {
                which += 1;
                Ok::<_, &str>([which; 32])
            };
            let mut pool = Pool::new();
            // Five-byte draws: the seventh starts at byte 30 of a 32-byte block, so it takes two
            // bytes from block 1 and three from block 2.
            for _ in 0..6 {
                assert_eq!(pool.take(5, &mut generate).unwrap().length_bytes, 5);
            }
            let taken = pool.take(5, &mut generate).unwrap();
            assert_eq!(taken.length_bytes, 5);
            assert_eq!(taken.word.to_le_bytes()[..5], [1, 1, 2, 2, 2]);
        });
    }

    /// **A device that stops answering produces its error, not zeros.** The distinction is the
    /// whole of an entropy service's honesty: a client that asked for eight bytes must be told
    /// why it got none, or it will treat eight zeros as entropy.
    #[test]
    fn a_dry_device_returns_its_error_rather_than_padding() {
        within_a_deadline(|| {
            let mut answers = 1;
            let mut generate = || {
                if answers > 0 {
                    answers -= 1;
                    Ok([0xff; 32])
                } else {
                    Err("dry")
                }
            };
            let mut pool = Pool::new();
            assert_eq!(pool.take(8, &mut generate).unwrap().length_bytes, 8);
            // Drain the one block this generator will ever give: 32 bytes, so three more eights.
            for _ in 0..3 {
                assert_eq!(pool.take(8, &mut generate).unwrap().length_bytes, 8);
            }
            assert_eq!(
                pool.take(8, &mut generate),
                Err(Error {
                    served_length_bytes: 0,
                    source: "dry"
                })
            );
        });
    }

    /// **A served byte is not still sitting in the buffer.** Reading the same region back after a
    /// take must not reproduce it; the pool zeroes behind its cursor.
    #[test]
    fn a_served_byte_is_zeroed_behind_the_cursor() {
        within_a_deadline(|| {
            let mut generate = || Ok::<_, &str>([0xa5; 32]);
            let mut pool = Pool::new();
            assert_eq!(
                pool.take(8, &mut generate),
                Ok(TakenBytes {
                    length_bytes: 8,
                    word: 0xa5a5_a5a5_a5a5_a5a5
                })
            );
            assert_eq!(pool.buffer[..8], [0u8; 8]);
            assert_eq!(pool.remaining_bytes(), 24);
        });
    }

    /// **A refill zeroes what it discards, and so does a drop.** Both go through `zero_buffer`,
    /// which is what this checks; that `Drop` calls it is visible only in memory a safe test cannot
    /// read after the drop.
    #[test]
    fn zero_buffer_clears_every_byte() {
        let mut pool = Pool::new();
        pool.refill(&mut || Ok::<_, &str>([0x5a; 32])).unwrap();
        pool.zero_buffer();
        assert_eq!(pool.buffer, [0u8; 32]);
    }

    /// **A refill that gets no answer leaves the pool as it was**, so a dry device never turns
    /// unserved bytes into zeros a later take would serve, and the generator's error comes back
    /// whole.
    #[test]
    fn a_refused_refill_leaves_the_pool_unchanged() {
        let mut pool = Pool::new();
        pool.refill(&mut || Ok::<_, &str>([0x5a; 32])).unwrap();
        assert_eq!(
            pool.refill(&mut || Err("dry")),
            Err(Error {
                served_length_bytes: 0,
                source: "dry"
            })
        );
        assert_eq!(pool.buffer, [0x5a; 32]);
        assert_eq!(pool.remaining_bytes(), 32);
    }

    /// **`Debug` prints the count and never the bytes.** A pool full of `0xa5` prints no `165`,
    /// the byte's decimal spelling that a derived `Debug` would repeat 32 times.
    #[test]
    fn debug_prints_the_remaining_count_and_not_the_buffer() {
        let mut pool = Pool::new();
        pool.refill(&mut || Ok::<_, &str>([0xa5; 32])).unwrap();
        let printed = format!("{pool:?}");
        assert_eq!(printed, "Pool { remaining_bytes: 32, .. }");
        assert!(!printed.contains("165"));
    }

    /// **A caller asking for more than a word gets a word**, not a shift-left overflow. The wire
    /// format clamps first, so this is defense at the API rather than a live path.
    #[test]
    fn a_request_larger_than_the_word_is_clamped() {
        within_a_deadline(|| {
            let mut generate = || Ok::<_, &str>([0x11; 32]);
            let mut pool = Pool::new();
            assert_eq!(
                pool.take(64, &mut generate),
                Ok(TakenBytes {
                    length_bytes: 8,
                    word: 0x1111_1111_1111_1111
                })
            );
        });
    }

    /// **Every named bit is the bit its own documentation says it is, and no two bits in a
    /// register are the same bit.**
    ///
    /// A transcription check: the constants came off \[trm\]'s tables by hand, and a bit copied to
    /// the wrong line, or a `<<` turned `>>` that takes a bit to zero, passes every test that does
    /// not name the bit it exercises. A mutation sweep found fifteen survivors of that shape. A
    /// duplicated bit inside one register is the copy-and-paste mistake the table invites.
    #[test]
    fn every_named_bit_is_the_bit_the_datasheet_names() {
        // One row per named bit: (register, name, bit index, constant). The indices are \[trm\]'s
        // own numbering, repeated from each constant's doc comment so the two cannot drift apart
        // silently. Flat rather than grouped by register, so the table reads down the page the way
        // the datasheet's own does.
        let named: [(&str, &str, u32, u32); 26] = [
            ("MODE", "R256", 3, MODE_256_BIT_OUTPUT),
            ("SMODE", "MISSION_MODE", 8, STATUS_MODE_MISSION_MODE),
            ("STAT", "NONCE_MODE", 2, STATUS_NONCE_MODE),
            ("STAT", "R256", 3, STATUS_256_BIT_OUTPUT),
            ("STAT", "MISSION_MODE", 8, STATUS_MISSION_MODE),
            ("STAT", "SEEDED", 9, STATUS_SEEDED),
            ("STAT", "SRVC_RQST", 27, STATUS_SERVICE_REQUEST),
            ("STAT", "RAND_GENERATING", 30, STATUS_GENERATING),
            ("STAT", "RAND_RESEEDING", 31, STATUS_RESEEDING),
            ("IE", "RAND_RDY_EN", 0, INTERRUPT_ENABLE_RANDOM_NUMBER_READY),
            ("IE", "SEED_DONE_EN", 1, INTERRUPT_ENABLE_SEED_DONE),
            ("IE", "AGE_ALARM_EN", 2, INTERRUPT_ENABLE_AGE_ALARM),
            ("IE", "RQST_ALARM_EN", 3, INTERRUPT_ENABLE_REQUEST_ALARM),
            (
                "IE",
                "LFSR_LOCKUP_EN",
                4,
                INTERRUPT_ENABLE_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
            ),
            ("IE", "GLBL_EN", 31, INTERRUPT_ENABLE_GLOBAL),
            ("ISTAT", "RAND_RDY", 0, INTERRUPT_STATUS_RANDOM_NUMBER_READY),
            ("ISTAT", "SEED_DONE", 1, INTERRUPT_STATUS_SEED_DONE),
            ("ISTAT", "AGE_ALARM", 2, INTERRUPT_STATUS_AGE_ALARM),
            ("ISTAT", "RQST_ALARM", 3, INTERRUPT_STATUS_REQUEST_ALARM),
            (
                "ISTAT",
                "LFSR_LOCKUP",
                4,
                INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
            ),
            (
                "FEATURES",
                "MM_RESET_STATE",
                3,
                FEATURES_MISSION_MODE_RESET_STATE,
            ),
            (
                "FEATURES",
                "RAND_SEED_AVAIL",
                2,
                FEATURES_RANDOM_SEED_AVAILABLE,
            ),
            (
                "BCONF",
                "AUTO_RESEED_LOOPBACK",
                5,
                BUILD_CONFIGURATION_AUTOMATIC_RESEED_LOOPBACK,
            ),
            (
                "BCONF",
                "MODE_AFTER_RST",
                4,
                BUILD_CONFIGURATION_MISSION_MODE_AFTER_RESET,
            ),
            (
                "BCONF",
                "PRNG_LEN_AFTER_RST",
                3,
                BUILD_CONFIGURATION_OUTPUT_WIDTH_AFTER_RESET,
            ),
            (
                "BCONF",
                "MAX_PRNG_LEN",
                2,
                BUILD_CONFIGURATION_WIDEST_OUTPUT_256_BIT,
            ),
        ];
        // The `CTRL_*` constants are deliberately absent: they are an enumerated command value
        // (0, 1, 2, 3) written to one field, not bits in a mask, so neither assertion below is
        // true of them and neither would mean anything if it were.

        for &(register, name, index, value) in &named {
            assert_eq!(
                value.count_ones(),
                1,
                "{register}.{name} is not one bit: {value:#010x}"
            );
            assert_eq!(
                value.trailing_zeros(),
                index,
                "{register}.{name} is at bit {}, and its own documentation says {index}",
                value.trailing_zeros()
            );
        }

        for (a, &(register_a, name_a, _, value_a)) in named.iter().enumerate() {
            for &(register_b, name_b, _, value_b) in &named[a + 1..] {
                if register_a == register_b {
                    assert_ne!(
                        value_a, value_b,
                        "{register_a}.{name_a} and {register_b}.{name_b} are the same bit"
                    );
                }
            }
        }
    }

    /// **The multi-bit fields sit where their sources put them**: `STAT.LAST_RESEED` at bits 16 to
    /// 18, clear of every single `STAT` bit this crate names, and `FEATURES.MAX_RAND_LENGTH` at
    /// bits 0 and 1, clear of the two `FEATURES` bits.
    #[test]
    fn the_multi_bit_fields_are_where_their_sources_put_them() {
        assert_eq!(STATUS_LAST_RESEED_MASK, 0x0007_0000);
        assert_eq!(
            STATUS_LAST_RESEED_MASK >> STATUS_LAST_RESEED_SHIFT,
            STATUS_LAST_RESEED_UNSEEDED
        );
        for bit in [
            STATUS_NONCE_MODE,
            STATUS_256_BIT_OUTPUT,
            STATUS_MISSION_MODE,
            STATUS_SEEDED,
            STATUS_SERVICE_REQUEST,
            STATUS_GENERATING,
            STATUS_RESEEDING,
        ] {
            assert_eq!(STATUS_LAST_RESEED_MASK & bit, 0, "{bit:#010x}");
        }
        assert_eq!(FEATURES_WIDEST_OUTPUT_MASK, 0b11);
        assert_eq!(
            FEATURES_WIDEST_OUTPUT_256_BIT & !FEATURES_WIDEST_OUTPUT_MASK,
            0
        );
        assert_eq!(FEATURES_WIDEST_OUTPUT_256_BIT, 1);
        for bit in [
            FEATURES_MISSION_MODE_RESET_STATE,
            FEATURES_RANDOM_SEED_AVAILABLE,
        ] {
            assert_eq!(FEATURES_WIDEST_OUTPUT_MASK & bit, 0, "{bit:#010x}");
        }
    }

    /// **The eight seed words are four bytes apart from `SEED0` at `0x40`**, as the eight `RAND`
    /// words are from `RAND0` at `0x20`.
    #[test]
    fn the_seed_and_random_number_words_are_consecutive() {
        use registers::*;
        let seeds = [
            SEED_0_REGISTER,
            SEED_1_REGISTER,
            SEED_2_REGISTER,
            SEED_3_REGISTER,
            SEED_4_REGISTER,
            SEED_5_REGISTER,
            SEED_6_REGISTER,
            SEED_7_REGISTER,
        ];
        let random_numbers = [
            RANDOM_NUMBER_0_REGISTER,
            RANDOM_NUMBER_1_REGISTER,
            RANDOM_NUMBER_2_REGISTER,
            RANDOM_NUMBER_3_REGISTER,
            RANDOM_NUMBER_4_REGISTER,
            RANDOM_NUMBER_5_REGISTER,
            RANDOM_NUMBER_6_REGISTER,
            RANDOM_NUMBER_7_REGISTER,
        ];
        for (i, (&seed, &random_number)) in seeds.iter().zip(&random_numbers).enumerate() {
            assert_eq!(seed, 0x40 + 4 * i as u32);
            assert_eq!(random_number, 0x20 + 4 * i as u32);
        }
    }

    /// **Every register offset is the one \[trm\]'s memory map gives**, pinned row by row to the
    /// manual's summary table so a later edit cannot move one away from it unnoticed. The `RAND`
    /// and `SEED` rows past the first are covered by the stride test above.
    #[test]
    fn every_register_offset_is_the_manuals() {
        use registers::*;
        let map: [(&str, u32, u32); 12] = [
            ("CTRL", 0x00, CONTROL_REGISTER),
            ("STAT", 0x04, STATUS_REGISTER),
            ("MODE", 0x08, MODE_REGISTER),
            ("SMODE", 0x0C, STATUS_MODE_REGISTER),
            ("IE", 0x10, INTERRUPT_ENABLE_REGISTER),
            ("ISTAT", 0x14, INTERRUPT_STATUS_REGISTER),
            ("FEATURES", 0x1C, FEATURES_REGISTER),
            ("RAND0", 0x20, RANDOM_NUMBER_0_REGISTER),
            ("SEED0", 0x40, SEED_0_REGISTER),
            ("AUTO_RQSTS", 0x60, AUTOMATIC_RESEED_REQUESTS_REGISTER),
            ("AUTO_AGE", 0x64, AUTOMATIC_RESEED_AGE_REGISTER),
            ("BUILD_CONFIG", 0x68, BUILD_CONFIGURATION_REGISTER),
        ];
        for (name, manual, constant) in map {
            assert_eq!(constant, manual, "{name}");
        }
    }

    /// **[`INTERRUPT_STATUS_DOCUMENTED_BITS_MASK`] is five distinct bits**, which is what makes the write-1-to-clear an
    /// acknowledgement of exactly the bits this crate can name rather than a `!0` that swallows
    /// whatever else the block latched. Disjointness is the reason it may be written with either
    /// `|` or `^`, which a mutation sweep had to argue for four surviving mutants and would rather
    /// a reader could simply check.
    #[test]
    fn the_clear_mask_is_every_named_istat_bit_and_nothing_else() {
        assert_eq!(
            INTERRUPT_STATUS_DOCUMENTED_BITS_MASK.count_ones(),
            5,
            "{INTERRUPT_STATUS_DOCUMENTED_BITS_MASK:#010x}"
        );
        for bit in [
            INTERRUPT_STATUS_RANDOM_NUMBER_READY,
            INTERRUPT_STATUS_SEED_DONE,
            INTERRUPT_STATUS_AGE_ALARM,
            INTERRUPT_STATUS_REQUEST_ALARM,
            INTERRUPT_STATUS_LINEAR_FEEDBACK_SHIFT_REGISTER_LOCKUP,
        ] {
            assert_eq!(
                INTERRUPT_STATUS_DOCUMENTED_BITS_MASK & bit,
                bit,
                "{bit:#010x} is not in the clear mask"
            );
        }
    }

    /// **`take` returns**, and what this asserts is that it returns at all rather than what it
    /// returns.
    ///
    /// Every pass of the gather loop must make progress (refill, copy, advance cursor and count);
    /// break one and the call never answers. A mutation sweep found four such mutants, each of
    /// which hung the suite, so this test runs `take` under a deadline.
    #[test]
    fn take_returns_rather_than_spinning() {
        assert_eq!(
            take_within_a_deadline(4, || Ok([0xab; 32])),
            Ok(TakenBytes {
                length_bytes: 4,
                word: 0xabab_abab
            })
        );
        assert_eq!(
            take_within_a_deadline(8, || Err("dry")),
            Err(Error {
                served_length_bytes: 0,
                source: "dry"
            })
        );

        // One answer and then nothing, so a single call crosses from "has bytes" to "dry".
        let mut answers = 1;
        assert_eq!(
            take_within_a_deadline(8, move || {
                if answers > 0 {
                    answers -= 1;
                    Ok([0x5a; 32])
                } else {
                    Err("dry")
                }
            })
            .map(|taken| taken.length_bytes),
            Ok(8)
        );
    }

    /// **`take_into` writes only the slice it was given.** Three bytes asked through a slice of a
    /// larger array come back in order, and the array's bytes outside the slice keep their marker.
    #[test]
    fn take_into_writes_only_its_slice() {
        let mut counter = 0u8;
        let (count, array) = within_a_deadline(move || {
            let mut array = [0xee_u8; 8];
            let mut generate = || {
                counter += 1;
                Ok::<_, &str>(core::array::from_fn(|i| counter.wrapping_add(i as u8)))
            };
            let count = Pool::new().take_into(&mut array[2..5], &mut generate);
            (count, array)
        });
        assert_eq!(count, Ok(()));
        assert_eq!(array, [0xee, 0xee, 1, 2, 3, 0xee, 0xee, 0xee]);
    }

    /// **A dry generator gets its error with a count of zero and an untouched slice**, never zeros
    /// counted as served.
    #[test]
    fn take_into_from_a_dry_generator_writes_nothing() {
        let (count, out) = within_a_deadline(|| {
            let mut out = [0xee_u8; 8];
            let count = Pool::new().take_into(&mut out, &mut || Err("dry"));
            (count, out)
        });
        assert_eq!(
            count,
            Err(Error {
                served_length_bytes: 0,
                source: "dry"
            })
        );
        assert_eq!(out, [0xee; 8]);
    }

    /// **`take_into` gathers across more than one refill** when the slice is longer than a block:
    /// forty bytes take two generations, served in order with no seam, and the pool keeps the
    /// second block's last 24 bytes. A generator that stops after one block returns its error with
    /// a count of 32, and the rest of the slice is left as it was.
    #[test]
    fn take_into_gathers_across_refills() {
        let (count, out, remaining_bytes) = within_a_deadline(|| {
            let mut block = 0u8;
            let mut generate = || {
                block += 1;
                Ok::<_, &str>(core::array::from_fn(|i| block * 100 + i as u8))
            };
            let mut pool = Pool::new();
            let mut out = [0u8; 40];
            let count = pool.take_into(&mut out, &mut generate);
            (count, out, pool.remaining_bytes())
        });
        assert_eq!(count, Ok(()));
        let expected: [u8; 40] = core::array::from_fn(|i| {
            if i < 32 {
                100 + i as u8
            } else {
                200 + (i - 32) as u8
            }
        });
        assert_eq!(out, expected);
        assert_eq!(remaining_bytes, 24);

        let (count, out) = within_a_deadline(|| {
            let mut answers = 1;
            let mut generate = || {
                if answers > 0 {
                    answers -= 1;
                    Ok([0x5a; 32])
                } else {
                    Err("dry")
                }
            };
            let mut out = [0xee_u8; 40];
            let count = Pool::new().take_into(&mut out, &mut generate);
            (count, out)
        });
        assert_eq!(
            count,
            Err(Error {
                served_length_bytes: 32,
                source: "dry"
            })
        );
        assert_eq!(out[..32], [0x5a; 32]);
        assert_eq!(out[32..], [0xee; 8]);
    }

    /// **The message says how far the request got, and the cause stays out of it.** The
    /// generator's error is reached through `source`, as decision rule 3 of the error convention
    /// gives it, so a caller printing the chain sees each level once.
    #[test]
    fn the_error_message_carries_the_count_and_the_source_carries_the_cause() {
        #[derive(Debug)]
        struct Lockup;
        impl core::fmt::Display for Lockup {
            fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                formatter.write_str("the core locked up")
            }
        }
        impl core::error::Error for Lockup {}

        let error = Error {
            served_length_bytes: 5,
            source: Lockup,
        };
        assert_eq!(
            error.to_string(),
            "the generator refused after 5 bytes were served"
        );
        let cause = core::error::Error::source(&error).expect("the generator's error");
        assert_eq!(cause.to_string(), "the core locked up");
    }

    /// A fresh [`Pool`] per call, because the point is the call and not the history.
    fn take_within_a_deadline(
        length_bytes: usize,
        mut generate: impl FnMut() -> Result<[u8; 32], &'static str> + Send + 'static,
    ) -> Result<TakenBytes, Error<&'static str>> {
        within_a_deadline(move || Pool::new().take(length_bytes, &mut generate))
    }

    /// The deadline itself: run `body` on a worker and fail if it has not finished in five
    /// seconds. Every test that calls [`Pool::take`] goes through this, because a `take` that
    /// stops making progress hangs the whole test binary otherwise, and a mutation sweep then
    /// reports a timeout instead of a caught mutant. A panic inside `body` is reported by the
    /// worker's own default hook and surfaces here as a closed channel.
    fn within_a_deadline<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(body());
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the body panicked (see above), or take never returned: its gather loop made no progress")
    }
}

#[cfg(kani)]
mod verification;
