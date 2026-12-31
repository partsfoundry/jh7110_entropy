# Changelog

One section per release, newest first: what changed and why, so a reader of the diff has the
sentence beside it.

## 0.3.0-pre.6

- Breaking: three public names change before the first release (2026-12-31 UTC).
  `sequence::SequenceError` is `sequence::Error`, because it is the module's only error type.
  `Error::bytes_served` is `served_length_bytes`, and `TakenBytes::byte_count` and the
  `byte_count` parameter of `Pool::take` are `length_bytes`, so each name says that it holds a
  length in bytes and not the bytes themselves.

## 0.3.0-pre.5

- `sequence::reseed` clears a latched `LFSR_LOCKUP` before its command and returns
  `SequenceError::Lockup` if the bit is set when the reseed finishes; before, it returned `Ok`.
  `bring_up` can return it too.

## 0.3.0-pre.4

- The register offsets and bits cite the JH7110 Technical Reference Manual's register map, with
  NetBSD's `jh7110_trng.c` and OpenBSD's `stfrng.c` as cross-checks, in place of the Linux driver
  they were first read from. No value changed. A test now holds every register offset to the
  manual's table. The aliases that spelled the vendor driver's names are gone, and OpenBSD's
  `RNG_CTRL_RANDOMIZE` and `RNG_CTRL_RESEED` join them.

## 0.3.0-pre.3

- A `sequence` module runs the bring-up and generation sequences over a `RegisterAccess` trait
  the caller implements with 32-bit reads and writes at `u32` offsets. `bring_up`, `reseed` and
  `generate` each take the caller's poll bound and return a `SequenceError` that says why they
  gave up. Each waits until no command is in flight before writing one, and `generate` reads the
  eight `RAND` words before it acknowledges `RAND_RDY`. A new proof covers both rules, and the
  example now calls these functions.
- `#![forbid(unsafe_code)]`: the crate had no `unsafe`, and now the compiler holds it to that.
- `#[must_use]` on `interrupt_line`, `is_status_okay` and `output_bytes`, and on the types
  `GenerationOutcome` and `TakenBytes`, so the compiler warns a caller that drops an answer. The
  pool's methods return a `Result`, which carries the warning already.
- `Pool::take_into` copies each run of bytes with `copy_from_slice` and zeroes the run with `fill`,
  in place of a loop over single bytes. It serves the same bytes and leaves the same zeros behind.
- An example, `examples/polling_driver.rs`, runs the bring-up and generation sequence against a
  register file in memory and feeds a `Pool`. `interrupt_line`, `output_bytes` and `Pool::refill`
  carry examples in their documentation.
- The documentation of `WORD_BYTES`, `Pool::remaining_bytes` and `Pool::take` says what each
  answers, and no longer describes a caller.
- Breaking: the generator handed to `Pool::refill`, `Pool::take_into` and `Pool::take` returns
  `Result<[u8; 32], E>` in place of `Option<[u8; 32]>`, so a lockup, an unseeded core and a
  timeout each keep their reason. The three return `Result<_, Error<E>>`: `refill` in place of a
  `bool`, `take_into` in place of a count, and `take` in place of a `TakenBytes` with a short
  count. `Error<E>` carries `bytes_served` and the generator's error as `source`, implements
  `Display` and, when `E` does, `core::error::Error`, under the crates' error convention.
- The proof `a_refusing_generator_shortens_the_count` is now
  `a_refusing_generator_reports_the_count_and_never_pads`, over `take_into`, and checks that the
  bytes past the count keep their old value.
- Breaking: the 26 register offsets in `registers` are `u32`, the width every register of the block
  fits in.
- Breaking: `generation_outcome` takes a `Status` and an `InterruptStatus`, one type per status
  register, in place of two `u32` words, so a call with the two swapped no longer compiles. Each
  wraps the word with `from_bits` and gives it back with `bits`.
- Breaking: `GenerationOutcome` is no longer `Clone`, `Copy`, `PartialEq` or `Eq`, and its `Debug`
  prints `Ready(..)` without the 32 bytes. Compare an outcome with `matches!`.
- Breaking: `GenerationOutcome` is `#[non_exhaustive]`; a `match` on it needs a wildcard arm.
- Breaking: `Discovered` is gone. No function took or returned it, and it had no place for the
  clocks and reset the node names. `COMPATIBLES`, `interrupt_line` and `is_status_okay` stay.
- Breaking: `Pool` is no longer `PartialEq` or `Eq`, which compared the bytes the pool still held.
- Breaking: `Pool::take` takes its count as a `usize`, and `TakenBytes::byte_count` and
  `WORD_BYTES` are `usize`, as `take_into` and `remaining_bytes` already were. `TakenBytes::word`
  stays a `u64`.

## 0.3.0-pre.2

- The crate's code is unchanged. The README names version 0.3.0-pre.1 as the one that ran on a
  VisionFive 2, gives the poll times measured there, and drops its test counts.

## 0.3.0-pre.1

- Breaking: `GenerationOutcome` has a fourth refusing variant, `WrongOutputWidth`, which
  `generation_outcome` answers when `STAT.R256` (`STATUS_256_BIT_OUTPUT`) is clear. In 128-bit mode
  only four of the eight `RAND` words carry the answer, and the decode used to serve all eight.
- `generation_outcome` answers `NotReady` while `STAT` reports a generation (`STATUS_GENERATING`) or a
  reseed (`STATUS_RESEEDING`) in flight, because the `RAND` words may be mid-rewrite and the other
  refusals would tell a caller to issue a command while one runs.
- Breaking: `Pool` is no longer `Clone` or `Copy`, since a copy serves the same bytes twice. Its
  `Debug` prints `remaining_bytes` and never the buffer. Dropping it zeroes the buffer, and
  `refill` zeroes the bytes it discards.
- Breaking: `Pool::remaining` is `Pool::remaining_bytes`, `Pool::take`'s parameter is
  `byte_count`, and `take` answers a `TakenBytes { byte_count, word }` in place of a `(u64, u64)`
  whose order a caller had to remember.
- `Pool::take_into` fills a caller's byte slice, across as many refills as it needs, and answers
  how many bytes it wrote, so a caller that wants bytes is not handed a word to take apart.
  `Pool::take` is `take_into` into eight bytes, read back as one word.
- Kani proves the two new decode rules and `Pool::take`: the count it serves, the order of the
  bytes across a refill, the zeroing behind the cursor, and the short count from a generator that
  refuses. Each new harness carries a falsification patch.
- The minimum Rust version is 1.85, the oldest toolchain the source builds and tests on, in place of
  1.88.

## 0.2.0

- Breaking: the crate now spells out every register offset, command value and bit constant. The
  offsets are `CONTROL_REGISTER`, `STATUS_REGISTER`, `MODE_REGISTER`, `STATUS_MODE_REGISTER`,
  `INTERRUPT_ENABLE_REGISTER`, `INTERRUPT_STATUS_REGISTER`, `FEATURES_REGISTER`,
  `RANDOM_NUMBER_0_REGISTER` to `RANDOM_NUMBER_7_REGISTER`, `SEED_0_REGISTER`, `SEED_7_REGISTER`,
  `AUTOMATIC_RESEED_REQUESTS_REGISTER`, `AUTOMATIC_RESEED_AGE_REGISTER` and
  `BUILD_CONFIGURATION_REGISTER`. The command values start with `CONTROL_COMMAND_`. The bit
  constants start with `MODE_`, `STATUS_`, `INTERRUPT_ENABLE_` or `INTERRUPT_STATUS_`, and
  `INTERRUPT_STATUS_DOCUMENTED_BITS_MASK` is the mask of every documented interrupt status bit.
- Each renamed item keeps the datasheet and driver spellings as `#[doc(alias)]`, so a search for
  `ISTAT`, `JH7110_TRNG_ISTATUS` or `RAND_RDY` still lands on it.
- Breaking: the `Discovered` fields are `registers_physical_address`, `registers_bytes` and
  `interrupt_line`, aliased `reg` and `interrupts` after the device-tree properties they hold.
- The parameters of `generation_outcome` are `status`, `interrupt_status` and `random_numbers`.
- The falsification patches follow the new names and still make each harness fail.

## 0.1.1

- The documentation no longer refers to any consumer of the crate.

## 0.1.0

- First version.
- Doc comments state the vendor tree's true random number generator (TRNG) node and five manual register descriptions in the
  crate's own words, so the crate copies no source text.
- Doc comments no longer cite a "Health testing" section that does not exist. `ISTAT_LFSR_LOCKUP` says
  the crate has no health test and that the question is open. The crate-level doc keeps the
  current status and leaves the dated history to the README.

## BUGS

- The template's lag check guards the CI pin, not this file; a change that matters to a user of
  the crate belongs in a release line here.
