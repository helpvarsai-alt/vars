# Changelog

## 0.2.0 - 2026-12-25

- `vars watch --agent claude|codex` reads the agent's own spend output and trips
  `--cap` (Claude dollars) or `--cap-tokens` (Codex tokens) without a wrapper.
- `vars snapshot`, `vars hook pre-tool-use|post-tool-use`,
  `vars install-hooks` and `vars uninstall-hooks` for agent hooks.
- Incremental snapshots hardlink unchanged files from the previous snapshot.
- macOS process checks use `ps` instead of `/proc`.
- README quick starts for Claude Code and Codex.

## 0.1.1 - 2026-12-25

Security and data-loss fixes after a red-team pass. See [REDTEAM.md](REDTEAM.md).

- `vars watch` no longer deletes a `--cost-log` file, and the spend cap trips.
- The time cap counts from agent start, not from the start snapshot.
- A failed checkpoint stops the agent and removes its run record, so no run is
  left without a guard.
- `vars scrub` keeps its backup in `.vars/backups/scrub/` instead of beside the
  log, so the backup cannot be snapshotted or committed. Key-file body lines
  (`id_rsa`, `*.pem`) are redacted too.
- Restore refuses `.vars/` and `.git/` paths and drops setuid, setgid and sticky
  bits.
- Backup folders are unique, and a repo lock (`flock` on `.vars/lock`) stops two
  writers at once.
- Corrupt manifests no longer panic; unreadable snapshots are reported.
- Spend parsing ignores clocks and timestamps.
- Snapshot reads use `O_NOFOLLOW`; a failed snapshot leaves no partial folder.
- Over-limit history is pruned oldest first before a new snapshot is written.
- `vars init`, `snapshots`, `stop` and `status` reject extra arguments.

## 0.1.0 - 2026-12-25

First release. Linux and macOS.

- `vars init`: creates `.vars/`, writes `config.v1`, adds `.vars/` to
  `.gitignore`, prints hook examples.
- `vars watch`: snapshots before the run, checkpoints when the tree changes,
  final snapshot on exit, stops the process group on a spend cap, time cap or
  interrupt.
- `vars snapshots`: id, UTC time, reason, file count, size and changes against
  the previous snapshot.
- `vars undo`: restores a snapshot with a pre-restore backup, path checks,
  symlink checks and SHA-256 verification before and after each write.
- `vars stop`: stops recorded live process trees with SIGTERM then SIGKILL.
- `vars scrub`: replaces exact secret values from local secret files in a log,
  streaming and with a backup.
- `vars status`: last snapshot, live runs, disk used.
- Snapshot limits: secret and build-output skips, 100 MB file cap, 2 GB total
  warning with oldest-first pruning.
- No third-party dependencies. MIT license.
