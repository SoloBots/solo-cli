# solo

`solo` is the command line hub for the SoloBots robot software. It sets up a
development machine, keeps track of where the team's repositories live, and
will grow into the one place to build and deploy code to the robots.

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

## Getting started

Run the setup once on every new machine:

```sh
solo init
```

`init` checks that `git`, `uv` and `npm` are installed and then asks how you
want to set up the repositories:

* **Clone them into a folder.** A folder picker opens. Every repository that
  isn't set up yet is cloned into the chosen folder. Repositories that are
  already cloned there are reused. A repository that is already registered
  somewhere else keeps its registration; use
  `solo init --repo solo-core=/new/path/solo-core` to move it.
* **Use repositories I already cloned.** You are asked for the folder of each
  repository. Leave an answer empty to skip it.

Either way, the location of every repository is saved to the solo config, so
other commands (for example `solo core status`) can find them. You can run
`solo init` again at any time to clone missing repositories or update paths.

### Repositories

| Name              | What it is                                      |
| ----------------- | ----------------------------------------------- |
| `solo-cli`        | This tool                                       |
| `solo-docs`       | Team documentation                              |
| `solo-core`       | Monolithic robot control software               |
| `solo-core-ros`   | ROS based robot control software                |
| `Network-Manager` | Robot network configuration                     |
| `GameController`  | Official RoboCup Humanoid League GameController |

The SoloBots repositories are cloned over SSH, so you need an
[SSH key registered with GitHub](https://docs.github.com/en/authentication/connecting-to-github-with-ssh).
Pass `--https` to clone over HTTPS instead.

### Non-interactive setup

Every question has a flag, which is handy for scripts and CI:

```sh
# Clone everything into ~/solobots without asking
solo init --yes --workspace ~/solobots

# Tell solo about a repository you cloned yourself
solo init --repo solo-core=~/code/solo-core

# Use your own solo-core and clone everything else
solo init --workspace ~/solobots --repo solo-core=~/code/solo-core

# Only register folders, never clone
solo init --no-clone --repo solo-core=~/code/solo-core --repo solo-docs=~/code/solo-docs
```

| Flag                 | Effect                                                                  |
| -------------------- | ----------------------------------------------------------------------- |
| `-w, --workspace`    | Folder to clone into, instead of the folder picker                      |
| `--repo NAME=PATH`   | Register an existing clone instead of cloning it (repeatable)           |
| `--no-clone`         | Never clone, only register                                              |
| `--https`            | Clone over HTTPS instead of SSH                                         |
| `--skip-deps`        | Skip the check for required programs                                    |
| `-y, --yes`          | Don't ask anything. Uses the saved workspace if `--workspace` is absent |

## Commands

| Command                    | Description                                                   |
| -------------------------- | ------------------------------------------------------------- |
| `solo init`                | Set up the machine and the repositories (see above)           |
| `solo config`              | Show the workspace and every registered repository            |
| `solo config path`         | Print the location of the config file                         |
| `solo core status`         | Show where solo-core is checked out and its git state         |
| `solo core compile-local`  | Build solo-core for this machine *(not implemented yet)*      |
| `solo core compile-robot`  | Cross compile solo-core for the robot *(not implemented yet)* |
| `solo robot init`          | Copy the robot files from solo-core to a robot over SSH        |
| `solo robot check`         | Check which of those files are present on a robot             |
| `solo gc [--port 3838]`    | Print the game state broadcast by a GameController            |

Run `solo help <command>` for all options.

### Setting up a robot

`solo robot init` copies the files a robot needs (sounds, configs, the USB
"brainwasher" script and its systemd/udev setup) from your solo-core checkout
to a robot over SSH:

```sh
solo robot init --dry-run           # list what would be copied
solo robot init -H 192.168.10.41    # asks for the password of `booster`
solo robot check -H 192.168.10.41   # verify the files are there
```

The list of files lives in solo-core, in
[`robot/files.toml`](https://github.com/SoloBots/solo-core/blob/main/robot/files.toml),
not in this tool. That way the files always match the solo-core branch you
have checked out, and adding a file to the robot needs no new release of
`solo`. solo-core therefore has to be set up first (`solo init`).

Files are uploaded to a temporary folder and then moved into place with
`install`. Entries marked `root = true` and the `after` commands run through
`sudo`, using the same password. Other options:

| Flag                 | Effect                                                   |
| -------------------- | -------------------------------------------------------- |
| `-H, --host`         | Robot IP or hostname (asked for if omitted)              |
| `-u, --user`         | SSH user, `booster` by default                           |
| `-p, --port`         | SSH port, 22 by default                                  |
| `-i, --identity`     | Log in with a private key instead of a password          |
| `--dry-run`          | Only list the files (`init` only)                        |

Set `SOLO_ROBOT_PASSWORD` to skip the password prompt in scripts.

### Interactive session

Start `solo` without arguments to get a prompt with history and arrow key
support. Type commands without the `solo` prefix:

```text
$ solo
solo> config
solo> core
solo (core)> status
solo (core)> back
solo> exit
```

`solo core` opens the session directly in core mode. Typing a command group
on its own (like `core`) enters that group, so
following commands don't need the prefix. `back` returns to the main prompt and
`exit`, `quit` or Ctrl+D leave the session.

## Configuration

The config is a small TOML file:

```toml
workspace = "/home/robot/solobots"

[repos]
GameController = "/home/robot/solobots/GameController"
solo-core = "/home/robot/code/solo-core"
solo-docs = "/home/robot/solobots/solo-docs"
```

It is stored in

* `$SOLO_CONFIG_DIR/config.toml` if `SOLO_CONFIG_DIR` is set,
* otherwise `$XDG_CONFIG_HOME/solo/config.toml`,
* otherwise `~/.config/solo/config.toml` (`%APPDATA%\solo\config.toml` on Windows).

You can edit it by hand, but `solo init --repo NAME=PATH` also checks that the
folder exists and is a git repository.

## Development

```sh
cargo run -- init --help   # run the CLI from source
cargo test                 # unit tests
cargo fmt                  # format
cargo clippy --all-targets -- -D warnings
```

CI runs formatting, clippy and the tests on every pull request. Install the
[pre-commit](https://pre-commit.com) hooks to catch problems before you push:

```sh
pre-commit install
```

Set `SOLO_CONFIG_DIR` to a scratch folder while testing so you don't overwrite
your real config.

### Project layout

```text
src/
├── main.rs            entry point and error reporting
├── shell.rs           interactive `solo>` session
├── config.rs          loading and saving the config file
├── repos.rs           the list of team repositories and git helpers
├── commands/          one module per subcommand
│   ├── init.rs
│   ├── config.rs
│   ├── core.rs
│   ├── robot.rs       `solo robot init` and `check`
│   └── gc.rs          GameController packet parser and listener
├── robot/             solo-core file manifest and the SSH client
└── ui/                prompts and the folder picker
```

Other commands should read repository locations through the config instead
of guessing paths:

```rust
let config = Config::load()?;
let core = config.require_repo("solo-core")?; // helpful error if it isn't set up
```

### Releasing

Push a tag that starts with `v` (for example `v0.2.0`). The release workflow
builds the binaries and attaches them to a GitHub release.
