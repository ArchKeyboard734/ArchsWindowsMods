# Working on AWM

## After every change to the program: rebuild, then relaunch

Always rebuild and relaunch AWM when a change is done, so the user is running it. AWM is their
taskbar, so it must be gone for as short as possible:

1. Build first, while the old AWM keeps running, and wait until the build has finished.
2. Only when it succeeded, end the running AWM and start the new build right away.

`.\relaunch.ps1` does both (`-Exe <path>` swaps in an exe that is already built). Never end AWM
before the new build is ready, and leave it running when the build fails. The version before is
kept as `awm.old.exe` next to `awm.exe`, and comes back by itself when the new one ends right away.
It never waits for the user, and never ask them to close AWM or one of its windows: AWM saves an
image that is open in EZ Image's editor when it quits.

Run `cargo test` before relaunching.

## Local builds are the same as the released ones

The user should see what everyone else sees, so both are built with the same Rust version
(`RUST_VERSION` in `.github/workflows/release.yml`; `relaunch.ps1` refuses another one), the linker
that comes with Rust (`.cargo/config.toml`), the same `Cargo.lock` (`--locked`) and the same
release profile. Change any of these for both at once. Don't relaunch a debug build.
