# Changelog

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
