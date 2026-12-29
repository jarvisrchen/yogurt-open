---
name: local-test-control
description: Read or control a meeting in the local-test copy of yogurt, the release that scripts/local-test/local.sh runs on port 7900. Use when handed a http://localhost:7900/meeting/<id> URL, when the user says "local-test" or "the test copy", or when asked about a meeting ("what was discussed", "my last meeting with Steven", "start recording") on a Mac that has ~/local-test and no `yogurt` command. On a Mac with both, a meeting question with no mention of the test copy belongs to yogurt-control.
---

# Read and control the local-test copy

The local-test copy is a full yogurt under another name, so every `yogurt ctl` command works on it.
It differs in three ways: the binary is `~/local-test/app/local-test`, the port is 7900, and the data directory is `~/local-test/data`.
`ctl` only finds it when told all three, so start every command with this prefix:

```
YOGURT_PORT=7900 YOGURT_DATA_DIR="$HOME/local-test/data" "$HOME/local-test/app/local-test" ctl
```

Use `$LOCAL_TEST_DIR` in place of `$HOME/local-test` when it is set.
Run the prefix with `status` first: it prints the active meeting and the active provider.
`error: no yogurt server answering on port 7900` means the copy is stopped, and `scripts/local-test/local.sh` starts it.
Reads fall back to the database (`source: db`) while it is stopped, so they still work.
Add `--help` to the prefix, or to any subcommand, for the full command list.

## Finding a meeting without a URL

`ctl meeting search <word> --json` is full-text over title, notes, and transcript.
Every word must appear, in any order, so search only the few words that matter, and quote an exact phrase.
`ctl meeting show last` is the most recent meeting.
`ctl meeting list --json --limit N` is the newest N rows, each a summary with no notes or transcript.
`ctl meeting summary <id>` reads a meeting's body.

The test copy holds a snapshot from the last `scripts/local-test/copy-data.sh` run plus whatever was recorded in it since.
When a meeting is missing, say that the snapshot may be older than the meeting.

Four rules:

- **Summary before transcript.** `ctl meeting summary` is small and `ctl meeting transcript` is large, so read the transcript only when the summary does not answer the question.
- **One recording at a time.** Run `status` before `ctl meeting start`, and check the main yogurt too when the Mac has one, since two recordings overlap audio captures.
- **Never cat or print the session token.** `ctl` handles auth itself.
- **Never drop the prefix.** A bare `yogurt ctl` reads the main yogurt's meetings, which is a different library.
