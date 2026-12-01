# Stranger run, 2026-12-01

The second run of this repository's stranger test, after the release review's interface changes
and before the next pre-release. This page records what the stranger did, what it found, and what
the README now says as a result.

## How it was run

- A fresh agent session. Its instructions said that any project-instruction or memory text in its
  context concerned other projects and that it should ignore that text.
- Its working directory held a fresh clone of `main` from GitHub at `d16c797`. Its instructions
  confined it to that directory and the scratch crate it wrote, and forbade reading anything else.
- The operator withheld the answer key by deleting `docs/stranger-test.md` and committing the
  deletion in the clone.
- Its guides were the README and the rustdoc (from `cargo doc --no-deps`), and it had to report as
  a finding every other file it read. It opened no source file and did not open the example.
- Task text, in short: get the crate building and its tests and proofs passing from the README;
  then, in a separate crate with a path dependency on the clone, write a program that exercises
  the status decoding, the pool and the sequence module over a fake `RegisterAccess`; then apply
  one falsification patch, check that its harness fails, and revert it. It was told to say
  whenever it guessed and to write down every question it would have asked a person.
- Every cargo and Kani command ran under a 12 GiB memory cap.

## Result

| Measure | Outcome |
|---|---|
| Build | passed, `cargo build` |
| Tests | passed: 41 unit tests and 10 doctests |
| Documentation | `cargo doc --no-deps` passed |
| Example | `cargo run --example polling_driver` printed 48 bytes and the 16 left in the pool |
| Bare metal | `cargo build --lib --target <target>` passed for the three targets the README names |
| Proofs | passed: `cargo kani`, 9 of 9 harnesses, in 2 minutes 5 seconds |
| One falsification | the patch of `verification::a_lockup_bit_is_never_overridden` applied, its harness ended `VERIFICATION:- FAILED` at its own assertion, and `git checkout -- src` left a clean tree that verified again |
| Its own program | decoded every `GenerationOutcome` variant, ran `bring_up`, `generate` and `reseed` over its own fake device (a lockup, a reseed, a stuck device answering `Busy`), checked that the last write of a generation acknowledges `RAND_RDY`, and drove the pool across a refill and with a refusing generator; every check passed |
| Files read beyond README and rustdoc | a listing of `falsifications/` |
| Installed by the stranger | nothing: Kani 0.68.0 and the three targets were already present, so the run did not test the install path |

## Questions, from its write-up

1. What must a fake `RegisterAccess` model? The README did not say which registers a minimal fake
   needs.
2. Where do the register constants live? The README named `INTERRUPT_STATUS_REGISTER` without
   saying it sits in `registers`, while the status bits sit at the crate root.

## Findings, and what changed

1. The README said `cargo kani` takes about a minute; the run took about two. It now says about
   two minutes, and that the two pool harnesses take most of it.
2. The README gave the falsification path as a pattern only, and did not say what a failure looks
   like among Kani's other output. It now gives one patch's path, the harness command, the line
   that marks the failure, and that the unsupported-construct lines are not it.
3. `--harness <name>` needs the full path. The README now gives one.
4. The README did not describe the example's fake device or say its bytes are not random. It now
   says what `SimulatedGenerator` models and that its bytes come from a counter.
5. The README did not say where the register offsets live. It now names the `registers` module.

The stranger also noted that the README gives no test counts, which is deliberate, and that the
hardware evidence names 0.3.0-pre.1 while the manifest reads 0.3.0-pre.2; the README already says
that no later commit has run on hardware.
