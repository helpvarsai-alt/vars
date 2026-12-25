# Red team pass on vars 0.1.1

Date: 2026-12-25. Scope: the `vars` source at commit before 0.1.1, attacked by
reading the code and by running probe scripts against the debug binary. Every
finding below was reproduced before it was fixed, and each fix has a test.

## Findings and fixes

| # | Area | Finding | Severity | Fix | Regression test |
|---|---|---|---|---|---|
| 1 | Watch / spend | `vars watch --cost-log FILE` deleted the user's cost file at start, so the spend cap could never trip and a user file was lost. | High | Delete only the default spend file under `.vars/tmp/`. Never touch a path the user named. | `cost_log_survives_and_the_spend_cap_trips` |
| 2 | Undo / data | A corrupted manifest with `%` before a multibyte character panicked `vars snapshots` and `vars undo` (exit 101) because of a broken UTF-8 slice in `unescape`. | Medium | Byte-safe unescape with a hex nibble helper. | `unescape_handles_multibyte_and_bad_percent`, `corrupted_manifest_never_panics` |
| 3 | Watch / cap | The time cap counted the start snapshot, not the agent. A 2 s cap on a big tree gave the agent about 1 s (probe: 10 ticks instead of about 20). | High | The cap clock starts after `spawn`, once the agent is running. | `time_cap_starts_when_the_agent_starts` |
| 4 | Scrub / secrets | The scrub backup was written next to the log (`agent.log.vars-backup-*`). The next snapshot copied it and it could be committed with the secret still in it. Probe found the secret inside `.vars/snapshots`. | High | Backups go to `.vars/backups/scrub/`, which is never snapshotted. | `scrub_backup_is_not_snapshotted` |
| 5 | Undo / state | Restore wrote to any path in the manifest, including `.vars/config.v1` and `.git/config`. A hostile or stale manifest could corrupt state or plant a git hook path. | Medium-High | Refuse paths whose first component is `.vars` or `.git`. | `protected_paths_are_never_restored` |
| 6 | Undo / data | Backup folders were named by the second. Two restores in one second shared a folder, and the second could overwrite the first pre-restore copy. | Medium | Unique backup folder with a counter. | `two_restores_keep_separate_backups` |
| 7 | Concurrency | No lock between commands. Two restores or scrubs could run at once, and a prune could delete a snapshot while a restore read it. | Medium | `flock` on `.vars/lock`. `undo` and `scrub` fail fast with a clear message; snapshot writes wait. | `restore_is_blocked_while_the_repo_lock_is_held`, `second_lock_fails_then_succeeds_after_drop` |
| 8 | Undo / security | A restored file kept setuid, setgid and sticky bits recorded in the manifest. | Medium | Mode is masked to `0o777`. | `restore_drops_setuid_bits` |
| 9 | Watch / spend | The spend parser took any number, so a cost log with a timestamp or `elapsed 3600` tripped the cap at once. | Medium | Only a bare number, or a number on a line naming `cost`, `spend`, `total`, `usd` or `$`. | `spend_parser_ignores_clocks_and_plain_prose` |
| 10 | Snapshot | Snapshot reads followed a symlink if the file changed between the directory check and the open. | Medium | `O_NOFOLLOW` plus a regular-file check for every snapshot read and snapshot blob read. | `copy_refuses_a_symlink` |
| 11 | Snapshot | A failed snapshot left a `.partial` folder in `.vars/tmp` forever. | Low-Medium | Every error path removes the partial folder. | `failed_snapshot_removes_the_partial_folder` |
| 12 | Robustness | `vars snapshots` silently hid snapshot folders with a corrupt manifest, so a user could not see or fix them. | Low-Medium | `list_with_errors`: a warning names each unreadable snapshot. | `corrupt_manifest_is_reported_not_hidden`, `corrupt_snapshot_is_reported` |
| 13 | Watch | A failed checkpoint snapshot returned an error and left the agent running with no run record, so `vars stop` could not find it. | High | On checkpoint failure, stop the process tree, wait, then return the error. | `failed_checkpoint_stops_the_agent_and_drops_the_record` |
| 14 | Snapshot / disk | Pruning ran only after a new snapshot was fully written, so an over-limit state could grow further and fill the disk first. | Low-Medium | Prune oldest (keeping the latest) before writing a new snapshot. | `over_limit_history_is_pruned_before_writing` |
| 15 | CLI | `vars init|snapshots|status|stop extra` ignored the extra argument. | Low | Reject extra arguments with a clear message and exit 2. | `extra_arguments_are_rejected` |

Additional hardening without its own regression test: if `vars stop` cannot stop
a tree, it now keeps the run record so the user can retry instead of losing the
pid. This path needs a process that survives SIGKILL, which cannot be built
reliably in a test.

## What was checked and found correct

- Restore never deletes files. It only writes paths that exist in the snapshot,
  always through a temp file and rename.
- A restore that finds a symlink at the target replaces the link, and does not
  write through it (probe and test).
- A read-only target file and a file that grew or shrank restore correctly, and
  the pre-restore version is kept.
- Paths with spaces, newlines and unicode survived snapshot and restore with
  matching checksums (escape/unescape round trip).
- Paths with `..`, absolute paths, and symlinks on a parent path are refused.
- `.vars/` inside the watched tree is skipped, and its bytes never enter a
  snapshot.
- Secret files are skipped by name, and a test scans all snapshot bytes for the
  secret value.
- `--cap` with no cost source prints that it cannot trip; the time cap still
  works.
- Process group kills cover the foreground and a background child, and `vars
  stop` stops a run started in another terminal.
- A second `vars` command gets a clear lock message, not a panic.

## What could not be tested

- macOS. Only a Linux VM was available. The code paths for macOS differ in
  `/proc` use: zombie detection, start-time check for pid reuse, and group
  liveness fall back to `kill(-pgid, 0)`.
- A live Claude Code or Codex run. No agent is installed here.
- `.vars` on a different disk. The design keeps temp files on the same disk as
  the target (temp file in the target folder, snapshot partial inside `.vars`),
  but this was not measured.
- `SIGKILL` of `vars` itself. The run record and the agent survive by design,
  and `vars stop` handles it, but no test kills `vars` hard.
- Very large files, sparse files and filesystems that report ENOSPC. The
  partial-cleanup path is tested with a read-only folder, not a full disk.

## Residual risks, now written in the README

- A secret can reach a snapshot through a hard link with a normal name, through
  a multiline or UTF-16 secret that `scrub` cannot parse, or through a file that
  is written by the agent during a checkpoint (torn copy).
- The spend cap is only as good as the file that reports dollars.
- Preview builds of macOS may reap zombies differently; the tool may wait 2 s
  and print "may still run" when a killed child stays a zombie.
- Pruning before writing means a failed new snapshot can leave older snapshots
  deleted. This trades history for disk space on purpose.

# Red team pass on vars 0.2.0

Date: 2026-12-25. Scope: spend parsing, hooks, incremental snapshots, macOS
process checks, and honesty of the published numbers.

## Findings and fixes

| # | Area | Finding | Severity | Fix | Regression test |
|---|---|---|---|---|---|
| 1 | Spend parsing | ANSI colour codes and a trailing CR could hide a cost line, so `--cap` never tripped. | High | Strip ANSI and trim CR before parsing. | `ansi_and_crlf_are_parsed` |
| 2 | Spend parsing | A comma in a dollar amount (`$1,234.56`) was cut at the comma, undercounting spend. | Medium | Allow commas in `parse_dollar` and drop them before parse. | `comma_dollars_parse` |
| 3 | Spend parsing | A price such as `$3.00 per 1M tokens` could be read as total spend. | Medium | Only lines with a cost label (`estimated cost:`, `total cost:`) or `total_cost_usd` JSON count. | `price_per_million_is_ignored` |
| 4 | Spend parsing | Repeated identical cost lines could double count; ordinary text such as `cached 1500 tokens` could count as tokens. | Medium | `set_spend`/`set_tokens` take the max seen value; token parsing requires the agent's own format. | `repeated_cost_lines_do_not_double_count`, `cached_tokens_text_does_not_count` |
| 5 | Incremental snapshot | Reuse on mtime and size alone could share a blob for a file changed in the same second. | High | Check the content hash and the recorded mode before hardlinking. | `same_second_change_is_not_reused` |
| 6 | Incremental snapshot | A restore, scrub or in-place edit could in theory change a snapshot through a shared hardlink. | High | Snapshots are never modified after creation; reuse now requires a matching hash, and restore writes through a temp file and rename. Verified by test. | `unchanged_snapshots_share_a_blob_but_edits_do_not_corrupt_old` |
| 7 | Hooks | `vars hook` read all of stdin and could block on a large payload or on a held repo lock. | Medium | Read at most 1 MB and use a non-blocking snapshot (`try_create`). | code review |
| 8 | Hooks / CLI | `vars snapshot` accepted many positional arguments and used the last one. | Low | Reject more than one reason. | code review |
| 9 | Install hooks | A read-only settings file or a copy error was ignored. | Low | Propagate copy and write errors. | code review |
| 10 | macOS / build | `proc_state` was dead code on macOS and failed clippy. | Low | Remove the unused fallback. | CI |
| 11 | Honesty | README claimed 1,509,728 bytes and ~1.5 MB; the static build is 1,687,168 bytes. Benchmark numbers were stale. | Medium | Re-measured on the final build and updated README. | manual |

## Hardlink safety

Proven for the normal case: snapshot blobs are immutable after creation, restore
writes through a temp file and rename, scrub does not touch snapshots, and the
agent does not write under `.vars/`. The reuse path now requires a matching
content hash and mode. The remaining theoretical risk is a process that edits a
file inside `.vars/snapshots/` directly; vars cannot protect against that.

## Re-measured numbers (final build)

- 14,000 files: snapshot 6.87 s, undo 4.99 s
- 20,000 files (81.9 MB): snapshot 5.25 s, restore 8.81 s, 2,270 files/s, 17,936 KiB peak RSS
- static binary: 1,687,168 bytes

## What was checked and found correct

- No `.rs` file opens a socket or runs `curl`/`wget`.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` pass on Linux.
- CI passed on Linux and macOS after the fixes.

## What is still untested

- A live Claude Code or Codex run.
- macOS-specific process checks beyond compilation and clippy.
- Hook behaviour against a real Claude Code session.
