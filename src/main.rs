//! Sync KOReader reading time into Obsidian daily notes.
//!
//! Fetches statistics.sqlite3 from the Kindle over SSH, sums reading time per
//! local day, and fills the `read:` frontmatter field of each daily note
//! (`<vault>/Journal/YYYY/YYYY-MM-DD.md` by default) with "N minutes".

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use chrono::{Days, Local, NaiveDate};
use clap::Parser;
use rusqlite::{Connection, OpenFlags};

#[derive(Parser)]
#[command(about = "Sync KOReader reading time into Obsidian daily notes")]
struct Args {
    #[arg(long, default_value = "192.168.0.17")]
    host: String,
    #[arg(long, default_value_t = 2222)]
    port: u16,
    #[arg(long, default_value = "root")]
    user: String,
    #[arg(long, default_value = "/mnt/us/koreader/settings/statistics.sqlite3")]
    remote_db: String,
    /// Obsidian vault holding the daily notes [default: ~/.obsidian]
    #[arg(long)]
    vault: Option<PathBuf>,
    /// Daily note path inside the vault, as a chrono format, without `.md`
    #[arg(long, default_value = "Journal/%Y/%Y-%m-%d")]
    note_format: String,
    /// Where the fetched DB is stored [default: ~/.cache/koreader-sync/statistics.sqlite3]
    #[arg(long)]
    cache: Option<PathBuf>,
    /// Use a local DB instead of fetching over SSH
    #[arg(long)]
    db: Option<PathBuf>,
    /// How many days back to sync
    #[arg(long, default_value_t = 60)]
    days: u64,
    /// Replace values already in the notes instead of keeping or adding to them
    #[arg(long)]
    overwrite: bool,
    #[arg(long)]
    dry_run: bool,
    /// List the books marked as finished on the Kindle, with dates, and exit
    #[arg(long)]
    finished: bool,
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn ssh(args: &Args, remote_cmd: &str) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args(["-p", &args.port.to_string()])
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
        .args(["-o", "StrictHostKeyChecking=accept-new"])
        .arg(format!("{}@{}", args.user, args.host))
        .arg(remote_cmd)
        .stderr(Stdio::piped());
    cmd
}

fn fetch_db(args: &Args, cache: &Path) -> Result<()> {
    fs::create_dir_all(cache.parent().unwrap())?;
    let tmp = cache.with_extension("tmp");
    // `cat` over ssh instead of scp: KOReader's dropbear ships without sftp-server.
    let out = ssh(args, &format!("cat '{}'", args.remote_db))
        .stdout(fs::File::create(&tmp)?)
        .output()
        .context("failed to run ssh")?;
    if !out.status.success() || fs::metadata(&tmp)?.len() == 0 {
        let _ = fs::remove_file(&tmp);
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        bail!(
            "could not fetch DB from {}:{}: {}",
            args.host,
            args.port,
            if err.is_empty() { "empty file" } else { err }
        );
    }
    fs::rename(&tmp, cache)?;
    Ok(())
}

/// Marks the start of each sidecar in the output of `FETCH_FINISHED`.
const SIDECAR_MARKER: &str = "==> ";

/// Prints every KOReader sidecar (`<book>.sdr/metadata.<ext>.lua`) whose
/// status is "complete", each preceded by a `SIDECAR_MARKER` line.
const FETCH_FINISHED: &str = r#"find /mnt/us -path '*.sdr/metadata.*.lua' -exec grep -l '\["status"\] = "complete"' {} + |
while IFS= read -r f; do echo "==> $f"; cat "$f"; done"#;

/// A book marked as finished in KOReader.
#[derive(Debug, PartialEq)]
struct Finished {
    /// The day its status last changed (YYYY-MM-DD).
    date: String,
    title: String,
    /// KOReader's partial MD5 of the file, which links it to the statistics DB.
    md5: Option<String>,
}

fn fetch_finished(args: &Args) -> Result<Vec<Finished>> {
    let out = ssh(args, FETCH_FINISHED)
        .output()
        .context("failed to run ssh")?;
    if !out.status.success() {
        bail!(
            "could not list finished books on {}:{}: {}",
            args.host,
            args.port,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let mut books = parse_finished(&String::from_utf8_lossy(&out.stdout));
    books.sort_by(|a, b| (&a.date, &a.title).cmp(&(&b.date, &b.title)));
    Ok(books)
}

/// Unquotes a Lua string literal as written by KOReader's serializer.
fn lua_string(s: &str) -> Option<String> {
    let s = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(chars.next()?);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Extracts the finished books from concatenated sidecars.
fn parse_finished(text: &str) -> Vec<Finished> {
    let mut books = Vec::new();
    for sidecar in text.split(SIDECAR_MARKER).filter(|s| !s.is_empty()) {
        let (path, body) = sidecar.split_once('\n').unwrap_or((sidecar, ""));
        let mut fields = BTreeMap::new();
        let mut section = "";
        for line in body.lines() {
            // KOReader writes one key per line, indented 4 spaces per level.
            let depth = line.len() - line.trim_start().len();
            let Some((key, value)) = line
                .trim()
                .strip_prefix("[\"")
                .and_then(|l| l.split_once("\"] = "))
            else {
                continue;
            };
            match depth {
                4 => section = if value == "{" { key } else { "" },
                8 if !section.is_empty() => {}
                _ => continue,
            }
            if let Some(v) = lua_string(value.trim_end_matches(',')) {
                fields.insert(format!("{section}.{key}"), v);
            }
        }
        if fields.get("summary.status").map(String::as_str) != Some("complete") {
            continue;
        }
        let Some(date) = fields.remove("summary.modified") else {
            continue;
        };
        // Sidecars of books marked finished without opening them have only a
        // path, so fall back to the file name.
        let title = fields
            .remove("doc_props.title")
            .or_else(|| fields.remove("stats.title"))
            .unwrap_or_else(|| {
                match fields.get(".doc_path") {
                    Some(doc) => Path::new(doc).file_stem(),
                    None => Path::new(path).parent().and_then(Path::file_stem),
                }
                .map_or_else(|| path.to_string(), |s| s.to_string_lossy().into_owned())
            });
        let md5 = fields.remove(".partial_md5_checksum");
        books.push(Finished { date, title, md5 });
    }
    books
}

/// The day each book (by MD5) was first read, from the statistics DB.
fn started_dates(db: &Path) -> Result<HashMap<String, String>> {
    let con = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db.display()))?;
    let mut stmt = con.prepare(
        "SELECT b.md5, date(min(p.start_time), 'unixepoch', 'localtime')
         FROM book b JOIN page_stat_data p ON p.id_book = b.id
         WHERE b.md5 IS NOT NULL
         GROUP BY b.md5",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn minutes_per_day(db: &Path, since: NaiveDate) -> Result<BTreeMap<String, i64>> {
    let since_ts = since
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .earliest()
        .context("invalid local start date")?
        .timestamp();
    let con = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db.display()))?;
    let mut stmt = con.prepare(
        "SELECT date(start_time, 'unixepoch', 'localtime') AS day, sum(duration)
         FROM page_stat_data
         WHERE start_time >= ?1
         GROUP BY day",
    )?;
    let rows = stmt.query_map([since_ts], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut stats = BTreeMap::new();
    for row in rows {
        let (day, secs) = row?;
        let minutes = (secs + 30) / 60;
        if minutes > 0 {
            stats.insert(day, minutes);
        }
    }
    Ok(stats)
}

enum Outcome {
    Set(String),
    /// The Kindle value was higher than the note's (e.g. paper reading), so
    /// both were added together.
    Added { note: String, total: String },
    Unchanged,
    /// The note already has a higher value (e.g. physical-book reading).
    KeptHigher(String),
    /// The note has a value we can't compare against.
    KeptUnparsed(String),
    NoFrontmatter,
}

/// Parses a duration like "35 minutes", "1 hour", "1h 30m" or "45" into minutes.
fn parse_minutes(s: &str) -> Option<i64> {
    let s = s.to_lowercase();
    let mut total = 0.0;
    let mut pending: Option<f64> = None;
    let mut rest = s.as_str();
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if rest.is_empty() {
            break;
        }
        let num_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if num_len > 0 {
            if pending.is_some() {
                return None;
            }
            pending = Some(rest[..num_len].parse().ok()?);
            rest = &rest[num_len..];
            continue;
        }
        let word_len = rest
            .find(|c: char| !c.is_alphabetic())
            .unwrap_or(rest.len());
        let factor = match &rest[..word_len] {
            "h" | "hr" | "hrs" | "hour" | "hours" => 60.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 1.0,
            "and" => {
                rest = &rest[word_len..];
                continue;
            }
            _ => return None,
        };
        total += pending.take()? * factor;
        rest = &rest[word_len..];
    }
    if let Some(n) = pending {
        total += n;
    }
    Some(total.round() as i64)
}

/// Returns the new note text (if it changed) and what happened.
///
/// An existing note value is treated as paper reading: when the Kindle value
/// is higher, the two are added; otherwise the note value is kept.
fn set_read(text: &str, minutes: i64, overwrite: bool) -> (Option<String>, Outcome) {
    let mut value = format!("{minutes} minutes");
    let mut added_to = None;
    let Some(rest) = text.strip_prefix("---") else {
        return (None, Outcome::NoFrontmatter);
    };
    let Some(end) = rest.find("\n---") else {
        return (None, Outcome::NoFrontmatter);
    };
    let (fm, body) = rest.split_at(end);

    let mut found = false;
    let mut lines = Vec::new();
    for line in fm.split('\n') {
        if let Some(current) = line.strip_prefix("read:") {
            found = true;
            let current = current.trim();
            if current == value {
                return (None, Outcome::Unchanged);
            }
            if !current.is_empty() && !overwrite {
                match parse_minutes(current) {
                    None => return (None, Outcome::KeptUnparsed(current.to_string())),
                    Some(m) if m >= minutes => {
                        return (None, Outcome::KeptHigher(current.to_string()));
                    }
                    Some(m) => {
                        value = format!("{} minutes", m + minutes);
                        added_to = Some(current.to_string());
                    }
                }
            }
            lines.push(format!("read: {value}"));
        } else {
            lines.push(line.to_string());
        }
    }
    if !found {
        lines.push(format!("read: {value}"));
    }
    let new = format!("---{}{}", lines.join("\n"), body);
    let outcome = match added_to {
        Some(note) => Outcome::Added { note, total: value },
        None => Outcome::Set(value),
    };
    (Some(new), outcome)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let home = home()?;
    let vault = args.vault.clone().unwrap_or_else(|| home.join(".obsidian"));

    let db = match &args.db {
        Some(db) => db.clone(),
        None => {
            let cache = args
                .cache
                .clone()
                .unwrap_or_else(|| home.join(".cache/koreader-sync/statistics.sqlite3"));
            fetch_db(&args, &cache)?;
            cache
        }
    };

    if args.finished {
        let started = started_dates(&db)?;
        println!("{:<10}  {:<10}  title", "started", "finished");
        for book in fetch_finished(&args)? {
            // Books marked finished without being read here have no stats.
            let start = book.md5.as_ref().and_then(|m| started.get(m));
            let start = start.map_or("?", String::as_str);
            println!("{start:<10}  {}  {}", book.date, book.title);
        }
        return Ok(());
    }

    let since = Local::now().date_naive() - Days::new(args.days.saturating_sub(1));
    let stats = minutes_per_day(&db, since)?;
    if stats.is_empty() {
        println!("No reading recorded since {since}.");
        return Ok(());
    }

    for (day, minutes) in &stats {
        let date = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
        let note = vault.join(format!("{}.md", date.format(&args.note_format)));
        let status = if !note.exists() {
            "note missing, skipped".to_string()
        } else {
            let text = fs::read_to_string(&note)?;
            let (new, outcome) = set_read(&text, *minutes, args.overwrite);
            if let (Some(new), false) = (new, args.dry_run) {
                fs::write(&note, new)?;
            }
            match outcome {
                Outcome::Set(v) => format!("set {v}"),
                Outcome::Added { note, total } => format!("added to '{note}', now {total}"),
                Outcome::Unchanged => "unchanged".into(),
                Outcome::KeptHigher(v) => format!("kept higher value '{v}'"),
                Outcome::KeptUnparsed(v) => format!("kept unrecognized value '{v}'"),
                Outcome::NoFrontmatter => "no frontmatter".into(),
            }
        };
        println!("{day}: {minutes:>4} min  {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "---\nguitar: 35 minutes\nread:\nchain: true\n---\n# 2026-09-29\nread: body\n";

    #[test]
    fn fills_empty_field() {
        let (new, _) = set_read(NOTE, 36, false);
        assert_eq!(
            new.unwrap(),
            "---\nguitar: 35 minutes\nread: 36 minutes\nchain: true\n---\n# 2026-09-29\nread: body\n"
        );
    }

    #[test]
    fn adds_to_lower_value() {
        let note = NOTE.replace("read:\n", "read: 15 minutes\n");
        let (new, outcome) = set_read(&note, 36, false);
        assert!(new.unwrap().contains("read: 51 minutes"));
        assert!(matches!(outcome, Outcome::Added { .. }));
        // A re-run sees the sum, which is higher than the Kindle value.
        let (new, _) = set_read(&note, 36, false);
        assert!(matches!(set_read(&new.unwrap(), 36, false), (None, Outcome::KeptHigher(_))));
    }

    #[test]
    fn keeps_higher_value_unless_overwrite() {
        let note = NOTE.replace("read:\n", "read: 1 hour\n");
        assert!(matches!(set_read(&note, 36, false), (None, Outcome::KeptHigher(_))));
        assert!(set_read(&note, 36, true).0.unwrap().contains("read: 36 minutes"));
    }

    #[test]
    fn keeps_unparsable_value() {
        let note = NOTE.replace("read:\n", "read: a chapter\n");
        assert!(matches!(set_read(&note, 36, false), (None, Outcome::KeptUnparsed(_))));
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_minutes("35 minutes"), Some(35));
        assert_eq!(parse_minutes("1 hour"), Some(60));
        assert_eq!(parse_minutes("4 hours"), Some(240));
        assert_eq!(parse_minutes("1h 30m"), Some(90));
        assert_eq!(parse_minutes("1 hour and 15 minutes"), Some(75));
        assert_eq!(parse_minutes("1.5 hours"), Some(90));
        assert_eq!(parse_minutes("45"), Some(45));
        assert_eq!(parse_minutes("a chapter"), None);
        assert_eq!(parse_minutes("10 20"), None);
    }

    #[test]
    fn idempotent() {
        let (new, _) = set_read(NOTE, 36, false);
        assert!(matches!(set_read(&new.unwrap(), 36, false), (None, Outcome::Unchanged)));
    }

    #[test]
    fn parses_finished_sidecars() {
        let text = r#"==> /mnt/us/documents/HP - Rowling.sdr/metadata.epub.lua
return {
    ["doc_path"] = "/mnt/us/documents/HP - Rowling.epub",
    ["partial_md5_checksum"] = "fb97f5",
    ["doc_props"] = {
        ["identifiers"] = "uuid:b068\
calibre:f679",
        ["title"] = "Harry Potter and the \"Stone\"",
    },
    ["stats"] = {
        ["title"] = "Stats title",
    },
    ["summary"] = {
        ["modified"] = "2026-10-06",
        ["status"] = "complete",
    },
}
==> /mnt/us/documents/Of Mice and Men - Steinbeck.sdr/metadata.epub.lua
return {
    ["doc_path"] = "/mnt/us/documents/Of Mice and Men - Steinbeck.epub",
    ["summary"] = {
        ["modified"] = "2026-07-20",
        ["status"] = "complete",
    },
}
==> /mnt/us/documents/No Path.sdr/metadata.epub.lua
return {
    ["summary"] = {
        ["modified"] = "2026-07-21",
        ["status"] = "complete",
    },
}
==> /mnt/us/documents/Reading.sdr/metadata.epub.lua
return {
    ["summary"] = {
        ["modified"] = "2026-07-22",
        ["status"] = "reading",
    },
}
"#;
        let book = |date: &str, title: &str, md5: Option<&str>| Finished {
            date: date.into(),
            title: title.into(),
            md5: md5.map(Into::into),
        };
        assert_eq!(
            parse_finished(text),
            [
                book(
                    "2026-10-06",
                    "Harry Potter and the \"Stone\"",
                    Some("fb97f5")
                ),
                book("2026-07-20", "Of Mice and Men - Steinbeck", None),
                book("2026-07-21", "No Path", None),
            ]
        );
    }

    #[test]
    fn adds_missing_field() {
        let (new, _) = set_read("---\na: 1\n---\nbody", 5, false);
        assert_eq!(new.unwrap(), "---\na: 1\nread: 5 minutes\n---\nbody");
    }
}
