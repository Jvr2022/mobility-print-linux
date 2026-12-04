<h1 align="center">Build from source</h1>

<p align="center">Set up Cargo, run the checks, and build the Rust app and Slint wizard.</p>

<p align="center">
  <a href="README.md">Docs home</a>
  ·
  <a href="releases.md#build-the-installers">Build an installer</a>
</p>

## Get the tools

CI uses Rust 1.97.1. Use a recent stable Rust toolchain with Cargo, rustfmt, and Clippy.

### Arch Linux

```sh
sudo pacman -S --needed base-devel rust pkgconf libcups glib2 fontconfig
```

### Debian

Install a current Rust toolchain with rustup and add the system libraries.

```sh
sudo apt install build-essential pkg-config libcups2-dev libglib2.0-dev libfontconfig1-dev
```

## Check and build

Run these commands from the repository root.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --release
```

The build produces `target/release/mobility-print` and `target/release/mobility-print-wizard`. Use a [distribution package](releases.md#build-the-installers) to exercise CUPS registration, browser link handling, and automatic sign-in. Run `mobility-print --help` for the terminal commands.

## Find your way around

- [`src/`](../src) contains printer discovery, CUPS integration, and the print backend.
- [`ui/`](../ui) contains the Slint interface. Its Rust controllers are in [`src/bin/`](../src/bin).
- [`ui/vendor/`](../ui/vendor) includes Slint Material Components 1.1.0, so builds can use local UI assets. The patched text field keeps password values out of the accessibility tree and names the password toggle.

The [Slint desktop license](../ui/vendor/LICENSE-Slint.md) is credited in **About Mobility Print**. The packages ship with the project's MIT license and the component and icon licenses.
