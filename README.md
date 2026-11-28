# reader

Fills the `read:` field of Obsidian daily notes
(`~/.obsidian/Journal/YYYY/YYYY-MM-DD.md`, see `--note-format`)
with reading time from KOReader's `statistics.sqlite3` on the Kindle.

```sh
nix run . --              # fetch over SSH, sync last 60 days
nix run . -- --dry-run    # show what would change
nix run . -- --overwrite  # always use the Kindle value
nix run . -- --db file.sqlite3  # use a local copy instead of SSH
nix run . -- --finished   # list finished books with start and finish dates
```

`--finished` reads KOReader's per-book sidecars (`<book>.sdr/metadata.*.lua`):
a book counts as finished when its status is "complete", and the finish date is
when that status was set. The start date is the first page turn in the
statistics DB, or `?` for books never read in KOReader.

- A value already in the note is treated as paper reading. If the Kindle value
  is higher, the two are added together; otherwise the note value is kept.
  `--overwrite` replaces it with the Kindle value instead.
- Days without a daily note are skipped.
- The Kindle needs Wi-Fi on and KOReader's SSH server running, with
  `~/.ssh/id_ed25519.pub` in `koreader/settings/SSH/authorized_keys`.

## Schedule

`flake.nix` exposes the package and a home-manager module that installs a
weekly user timer (Sundays 21:00, catches up if missed):

```nix
# flake inputs
reader.url = "git+file:///home/dsrojo/code/github.com/danielsrojo/reader";

# home-manager
imports = [ reader.homeManagerModules.default ];
services.koreader-sync.enable = true;  # options: host, port, vault, noteFormat, days, schedule
```

Only committed changes reach the consumer, after `nix flake update reader`.
Logs: `journalctl --user -u koreader-sync`.
