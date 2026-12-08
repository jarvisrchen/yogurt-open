# local-test

Two scripts that run the latest public yogurt release beside your everyday yogurt, with no Homebrew.
Use them to try a release the way a new user gets it, against a copy of your real data, without putting that data at risk.

```
scripts/local-test/local.sh                  # run the latest release on http://localhost:7900
scripts/local-test/local.sh update           # download the latest release again
scripts/local-test/copy-data.sh              # ~/.yogurt -> the test copy
scripts/local-test/copy-data.sh --to-yogurt  # the test copy -> ~/.yogurt
```

Everything lives in `~/local-test`, or in `$LOCAL_TEST_DIR` when that is set.

```
~/local-test/
  app/local-test    the release binary, renamed
  data/             its data directory: db.sqlite, notes/, keys.json
```

## local.sh

`local.sh` starts the release as a process named `local-test` on port 7900, with `~/local-test/data` as its data directory.
The first run downloads the release, and later runs start the copy already on disk.
`local.sh update` downloads the latest release again and replaces the app.
Any other arguments pass through to `yogurt start`, except `--port`, `--data-dir` and `--voice-shortcut`, which the script sets.

The download works like this:

1. It picks the tarball for this Mac's CPU from the latest release of `jarvisrchen/yogurt-releases`.
2. It checks the tarball against the release's `SHA256SUMS` and stops on a mismatch.
3. It unpacks into a temporary folder, renames the binary to `local-test`, and re-signs it ad hoc under that name.
   The release's own signature carries the identifier `yogurt`, and the re-sign gives the copy `local-test`.
4. It runs `--version` on the new binary, and only then replaces `app/`.
   A failed download leaves the previous app in place.

The test copy shares nothing with the main yogurt on 7878.
It has its own port, database, keys and process name.
Voice answers Option+S there, so its shortcut does not collide with the main yogurt or a dev worktree.

## copy-data.sh

`copy-data.sh` replaces one side's data with a snapshot of the other's.
With no flag it copies `~/.yogurt` into the test copy.
With `--to-yogurt` it copies the test copy back into `~/.yogurt`.

It copies three things: the database, the `notes/` folder, and `keys.json`.
Models, logs, backups and the session token stay where they are.

It replaces and never merges.
The source is never changed, and its app may keep running.
The destination's app must be stopped first.

A run goes in this order, and every check happens before anything in the destination changes:

1. It refuses to run while any process has the destination's database open.
   A running app would keep writing to the database that is about to be moved aside.
2. It snapshots the source database with SQLite's `.backup` into a temporary folder inside the destination.
   The snapshot is consistent even while the source's app is writing.
3. It compares database versions, and refuses the copy when the snapshot is newer than the destination's database.
   See [Database versions](#database-versions).
4. It copies `notes/` and builds the new `keys.json`.
   See [Keys and Cloud](#keys-and-cloud).
5. On the test side it deletes the previous `replaced-*` folder.
   It then moves the destination's current database, notes and keys into `replaced-<time>` inside the destination, and moves the snapshot into place.
   Interrupts are ignored during the swap, since stopping halfway would leave the destination with no database.

A run that fails or is refused before step 5 deletes its temporary folder and changes nothing.

### What happens to the replaced data

The data a copy replaces is kept in `replaced-<time>` inside the destination.
To undo a copy, stop the app and move that folder's contents back.

The test copy keeps only its newest `replaced-*` folder.
`~/.yogurt` keeps every one, because it holds the only copy of real meetings.
Each folder holds a full database and a full `keys.json`, so delete the ones in `~/.yogurt` by hand once you no longer need them.

### Database versions

Each yogurt release knows a database version, and each migration raises it by one.
An app upgrades an older database when it opens it, and refuses to open a newer one.

The two sides can drift apart.
A main yogurt built from source can be one migration ahead of the last public release.
A copy to the test side in that window would leave the release unable to start, so the script refuses it and prints both versions.
The copy works again after the next release and a `local.sh update`.
Copying back with `--to-yogurt` keeps working, because the newer app upgrades the older database.

When the destination has no database yet there is nothing to compare, so a first copy always goes ahead.

### Keys and Cloud

`keys.json` holds the API keys, the Yogurt Cloud connection, and the Pro license.
The copy carries every entry across except the Cloud connection.
Each side keeps its own, and a side with none stays signed out.
Supabase rotates a refresh token each time it is used, so two apps sharing one connection would keep signing each other out.

The new `keys.json` is written with mode 0600, like the original.

## Asking Claude about its meetings

`yogurt ctl` scans ports 7878 to 7898 and reads `~/.yogurt`, so it never finds the test copy on its own.
On a Mac with a main yogurt that is what you want: Claude keeps answering from your real meetings.

The `local-test-control` skill in `.claude/skills/` points `ctl` at the test copy instead.
Claude loads it inside this repo, and copying the folder to `~/.claude/skills/` makes it available everywhere.
It runs the test copy's own binary with its port and data directory:

```
YOGURT_PORT=7900 YOGURT_DATA_DIR="$HOME/local-test/data" "$HOME/local-test/app/local-test" ctl status
```

## Test

`scripts/tests/local-test_test.sh` runs `copy-data.sh` against a fake home directory, so it never reads the real `~/.yogurt`.
`just lint` runs it.
`local.sh` has no test, since it downloads a release.
