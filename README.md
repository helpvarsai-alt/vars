# vars

One Rust binary, zero accounts, zero network.

`vars watch --cap 2.00` guards the run. `vars undo` brings back the files it deleted.

Linux and macOS. No Windows in v1.

---

## The problem

AI coding agents break real work in ways git does not cover:

- They delete or overwrite files that git never held.
- Agent "rewind" misses shell changes, and it can fail without a message.
- They keep spending after you stop watching.
- Leftover agent processes eat RAM and CPU.
- A usage limit stops work in the middle of a task, and the work is gone.
- Secrets land in agent logs and commits.

## What vars does

- **Snapshot first.** `vars watch` saves the working tree before the agent starts
  and again after every risky checkpoint.
- **Stop the whole tree.** A spend cap or time cap kills the process group, not
  only the parent.
- **Bring files back.** `vars undo` restores deleted and changed files from a
  snapshot in one command.
- **Keep the current version.** Every restore saves the pre-restore state first.
- **Check checksums.** Every blob is hashed before the write and every written
  file is hashed again. Mismatches are reported, never hidden.
- **Never copy secrets.** `.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa*`,
  `credentials*`, `secrets*` and more are skipped and printed.
- **Never fill the disk.** Files over 100 MB are skipped, build output is
  skipped, and snapshots are pruned oldest first over 2 GB.
- **Redact logs.** `vars scrub FILE` replaces exact secret values with
  `[redacted]` and keeps a backup.

All of this works offline. There is no telemetry and no account. The crate has
no third-party dependencies.

## Install

From a clone:

```sh
cargo install --path .
```

After the first GitHub release (Linux x86_64, static):

```sh
curl -fsSL https://github.com/helpvarsai-alt/vars/releases/latest/download/vars-x86_64-unknown-linux-gnu.tar.gz | tar xz
sudo mv vars /usr/local/bin/
```

The binary is `vars`. The crate is named `vars-cli` because `vars` is already
taken on crates.io.

## Quick start

```sh
cd your-project
vars init

# Guard an agent session with a $2.00 spend cap
vars watch --cap 2.00 -- claude

# Or guard any shell command
vars watch --time 600 -- make test

# List snapshots
vars snapshots

# Bring files back
vars undo
```

Try the demo:

```sh
./demo.sh
```

## Use with Claude Code

```sh
cd your-project
vars init
vars install-hooks        # writes .claude/settings.json
vars watch --agent claude --cap 2.00 -- claude
```

Claude Code prints `Estimated cost: $X.XX`. vars reads that line and trips
`--cap` from it. The hooks snapshot before risky edits and checkpoint after.

## Use with Codex

```sh
cd your-project
vars init
vars watch --agent codex --cap-tokens 100000 -- codex
```

Codex prints token counts (`tokens used` / `Token usage: total=...`). vars trips
`--cap-tokens` from them. Codex has no stable hook file, so use `vars snapshot`
in your wrapper or set `VARS_AUTO_SNAPSHOT=1`.

## Hooks

`vars install-hooks` writes a Claude Code settings file with PreToolUse and
PostToolUse hooks. `vars uninstall-hooks` restores the previous file. For tools
without hooks, call `vars snapshot` yourself.

`demo.sh` makes 203 files, runs a fake agent that deletes them, then restores
them with `vars undo`.

## Commands

```
vars init
vars watch [--agent claude|codex] [--cap N] [--cap-tokens N] [--time SECS] [--cost-log FILE] [--checkpoint SECS] -- COMMAND [ARGS...]
vars snapshot [REASON]
vars snapshots
vars undo [SNAPSHOT]
vars stop
vars scrub FILE [--secret-file FILE]...
vars status
vars hook pre-tool-use|post-tool-use
vars install-hooks [claude|codex]
vars uninstall-hooks
```

### `vars init`

Creates `.vars/` with `snapshots/`, `runs/`, `backups/` and `tmp/`, writes a
config file, adds `.vars/` to `.gitignore`, and prints how to hook it up. It
does not change your shell or your agent. You call `vars watch` yourself, from
a shell alias, a task runner or a hook your agent supports.

### `vars watch`

Takes a snapshot before the command starts. While the command runs it:

- checks the time cap and the spend cap every 100 ms,
- takes a checkpoint snapshot every `--checkpoint` seconds (default 120, from
  config) when the tree changed,
- takes a final snapshot when the tree changed during the run,
- stops the whole process group on a cap hit, on Ctrl-C, or through `vars stop`.

Exit code 124 means a cap stopped the run. 130 means an interrupt.

**Spend source.** vars does not read your agent's billing. It reads a dollar
amount from a local file: `--cost-log FILE`, `$VARS_COST_LOG`, or the default
`$VARS_SPEND_FILE` that vars passes to the child (under `.vars/tmp/`). The file
holds one running total, for example `1.25` or `spend 1.25`. Only a bare number,
or a number on a line that names `cost`, `spend`, `total`, `usd` or `$`, counts;
clock values such as `elapsed 3600` and timestamps are ignored. vars never
deletes or edits a cost file you name. If nothing writes the file, `--cap`
cannot trip, and vars says so at start. The time cap always works.

### `vars undo`

Restores every file from the chosen snapshot (default: the latest), without
following symlinks and without writing outside the watched root. If a current
file was changed, it is copied into `.vars/backups/<time>-pre-undo/` before the
write. Files created after the snapshot are left in place. Restores never write
into `.vars/` or `.git/`, and setuid, setgid and sticky bits are dropped. The
command prints the number of files restored, the bytes, the seconds it took,
the backup path and the checksum result.

One `vars` command writes at a time. A second `vars undo` or `vars scrub` stops
with a clear message while another holds `.vars/lock`.

### `vars stop`

Reads the run records under `.vars/runs/` and stops each live process tree with
SIGTERM, then SIGKILL after 2 seconds. On Linux it checks the process start time
so a reused pid is not killed by mistake. Records for dead runs are removed. If
a tree does not stop, its record is kept so you can run `vars stop` again.

### `vars scrub`

Collects exact secret values from secret-pattern files in the repo (and from
`--secret-file`), then replaces those values in the given log. `KEY=value` and
`KEY: value` lines are read, and key files such as `id_rsa` and `*.pem` also
contribute their body lines. Values shorter than `min_secret_len` (default 8)
are ignored. The file is rewritten through a temp file and the original is kept
under `.vars/backups/scrub/`, so the backup is never snapshotted or committed.
Values are never printed.

### `vars status`

One screen: root, state size, snapshot count and total, last snapshot, recorded
runs and live runs.

## State layout

```
.vars/
  config.v1            plain key=value config
  snapshots/<id>/      manifest.v1 + files/ (full copies, no dedup)
  backups/<time>-pre-undo/
  runs/<id>.run
  tmp/
```

Snapshot ids look like `20261225T055132Z-watch-start`. `.vars/` is gitignored.

## Measured numbers

All numbers below come from this repository's tests on a 2 vCPU, 4 GB RAM VM
(Ubuntu 24.04, rustc 1.101.0, release build). They are not estimates.

| What | Files | Data | Result |
|---|---|---|---|
| 14k restore test (`tests/restore_14k.rs`) | 14,000 | 3.7 MiB | snapshot 9.00 s, undo 5.66 s |
| Big folder benchmark (`tests/bench.rs`) | 20,000 | 81.9 MB | snapshot 5.34 s, restore 9.78 s |
| Benchmark throughput | 20,000 | 81.9 MB | 2,044 files/s restore |
| Benchmark peak memory | 20,000 | 81.9 MB | 16,116 KiB (15.7 MiB) RSS |
| Second snapshot, unchanged tree | 20,000 | 81.9 MB | 5.45 s (was 7.32 s first run) |
| Demo (`demo.sh`) | 203 | 1.8 KiB | 1 file left after the fake agent, 203 after undo, undo 0.09 s (0.07 s on an earlier run) |
| Binary, Linux x86_64, `+crt-static` | | | 1,509,728 bytes, static-pie, no runtime library deps |

Reproduce:

```sh
cargo test --release --test restore_14k -- --nocapture
cargo test --release --test bench -- --ignored --nocapture
./demo.sh
```

## Tests

```sh
cargo test
```

- 47 unit tests: path safety (no writes outside the root, no symlink
  following), protected `.vars`/`.git` paths, the secret list, redaction,
  cap logic, spend parsing, pruning order, hashing, config, manifests, lock.
- 15 CLI tests on temp folders: init, watch, undo, pre-restore backup, a
  manifest entry that points outside the root, a corrupt manifest, time cap
  process-tree kill (foreground and background loops must stop), the cap clock
  starting at agent start, a cost file that must survive and trip the cap,
  `vars stop`, a failed checkpoint, scrub and its backup location, extra
  arguments.
- Integration test: create 14,000 files, delete the whole tree, `vars undo`,
  then check every file's content and SHA-256.
- Benchmark: 20,000 files of 4 KiB, measured snapshot time, restore time and
  peak RSS.

## Limits (read these)

- **Spend is only as good as your cost file.** Without a writer for the cost
  file, only the time cap can stop a run.
- **Checkpoints are on a timer, not semantic.** vars cannot know which agent
  step is risky. A checkpoint is made when the tree changed.
- **Full copies.** No dedup and no compression, so each snapshot costs about
  the size of the tree. The 2 GB total cap and pruning bound this.
- **Symlinks are not followed and not restored.** They are listed as skipped.
- **Secret files stay out of snapshots.** This is the point, but it means undo
  cannot restore a secret file that an agent deleted. Keep those in a password
  manager or your own backup.
- **Undo does not delete files the agent created.** It only restores paths that
  are in the snapshot. Review new files yourself.
- **Hard links become separate files** after a restore.
- **A child that calls `setsid()` leaves the process group** and can survive a
  cap kill. vars does not scan the whole system for such processes.
- **Checksum mismatch is reported, not repaired.** A damaged snapshot blob is
  skipped and named.
- **Tested with recorded Claude Code and Codex output lines, not a live run.** No
  agent was installed on the machine that built this. Spend parsing may miss a
  format the tools print in a version we did not capture.
- **Cost files are read strictly.** A cost file line counts only when it is a
  bare number or names `cost`, `spend`, `total`, `usd` or `$`. A line like
  `elapsed 3600` is ignored on purpose.
- **Hard links bypass the secret name list.** A hard link with a normal name to
  a secret file is copied as a normal file.
- **Multiline and non-UTF-8 secrets are not parsed by `scrub`.** The redaction
  list comes from `KEY=value` lines and from body lines of key files.
- **A checkpoint can catch a file in the middle of a write.** The copy is
  self-consistent, but it may mix two versions of that file.
- **Pruning happens before a new snapshot is written.** When the total is over
  the limit, old snapshots go first, even if the new snapshot then fails.
- **On macOS, pid reuse is checked with process elapsed time.** It is less exact
  than Linux's start-time check and can be fooled in rare cases. A zombie can
  also make `vars` wait up to 2 s and print "may still run" after a kill.
- **A hard kill of `vars` leaves a run record and a temp folder.** The agent
  keeps running by design and `vars stop` can still find it.
- **Linux and macOS only.**

## Config

`.vars/config.v1`:

```
max_file_bytes=104857600
warn_total_bytes=2147483648
checkpoint_secs=120
min_secret_len=8
ignore=.git,.vars,node_modules,target,dist,build,out,...
secrets=.env,.env.*,*.pem,*.key,id_rsa*,credentials*,...
```

Patterns are globs. A pattern with `/` matches the path, one without matches the
file name. `**` crosses directories. Sensitive files are always reported as
skipped.

## License

MIT. See [LICENSE](LICENSE).
