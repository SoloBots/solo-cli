# solo

`solo` is the command line hub for the SoloBots robot software. It sets up a
development machine, keeps track of where the team's repositories live, copies
setup files to robots, and will grow into the one place to build and deploy
code to the robots.

📖 **Documentation: <https://solobots.github.io/solo-docs/solo-cli/>**

```text
$ solo init --workspace ~/solobots
✨ Solo setup

🔍 Checking required programs
  ✅ git  /usr/bin/git
  ✅ uv   /home/robot/.local/bin/uv
  ✅ npm  /usr/bin/npm

📂 Workspace: /home/robot/solobots
  📥 Cloning solo-cli
  ...

📦 Repositories
  solo-cli         ✅ /home/robot/solobots/solo-cli
  solo-core        ✅ /home/robot/solobots/solo-core
  ...

💾 Saved to /home/robot/.config/solo/config.toml
```

## Installation

### Prebuilt binaries

Every tagged release publishes binaries for Linux (x86_64), macOS (Intel and
Apple Silicon) and Windows on the
[releases page](https://github.com/SoloBots/solo-cli/releases). Download the
one for your system, rename it to `solo` (`solo.exe` on Windows), make it
executable and put it somewhere on your `PATH`:

```sh
mkdir -p ~/.local/bin
chmod +x solo-linux-amd64
mv solo-linux-amd64 ~/.local/bin/solo
```

Make sure `~/.local/bin` is on your `PATH` (most Linux distributions add it
automatically once the folder exists; otherwise add
`export PATH="$HOME/.local/bin:$PATH"` to your shell profile).

### From source

You need a recent stable [Rust toolchain](https://rustup.rs) (edition 2024).

```sh
cargo install --git https://github.com/SoloBots/solo-cli
# or, from a clone of this repository
cargo install --path .
```

Or keep using the build in your clone: `solo install` adds
`alias solo=<clone>/target/release/solo` to `~/.bashrc`, so `solo` always runs
your latest `cargo build --release`:

```sh
cargo build --release
./target/release/solo install
```

## Quick start

```sh
solo init                          # check dependencies, clone and register the team repositories
solo config                        # show where everything lives
solo robot init -H <robot-ip>      # copy the robot files from solo-core to a robot
solo core deploy -H <robot-ip>     # build solo-core for the robot and copy it there
solo ml run <task>                 # train a solo-ml task on the HPC cluster
solo ml run --local <task>         # or run it on this machine
solo                               # interactive session
```

Run `solo help <command>` for all options.

## Documentation

The full guide lives on the docs site:
**[solobots.github.io/solo-docs/solo-cli](https://solobots.github.io/solo-docs/solo-cli/)**

* [Setting up a machine](https://solobots.github.io/solo-docs/solo-cli/init/) with `solo init`
* [Setting up a robot](https://solobots.github.io/solo-docs/solo-cli/robot/) with `solo robot`
* [Training on the HPC cluster](https://solobots.github.io/solo-docs/solo-cli/ml/) with `solo ml`
* [Command reference](https://solobots.github.io/solo-docs/solo-cli/commands/)
* [Configuration](https://solobots.github.io/solo-docs/solo-cli/configuration/)
* [Development](https://solobots.github.io/solo-docs/solo-cli/development/): building, testing and releasing

## Development

```sh
cargo run -- --help   # run the CLI from source
cargo test
cargo clippy --all-targets -- -D warnings
```

See the [development guide](https://solobots.github.io/solo-docs/solo-cli/development/)
for the project layout and how to release.
