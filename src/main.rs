//! Sync KOReader reading time into Obsidian daily notes.
//!
//! Fetches statistics.sqlite3 from the Kindle over SSH, sums reading time per
//! local day, and fills the `read:` frontmatter field of each daily note
//! (`<vault>/YYYY-MM-DD.md`) with "N minutes".

use std::{
    collections::BTreeMap,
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
    /// Where the fetched DB is stored [default: ~/.cache/koreader-sync/statistics.sqlite3]
    #[arg(long)]
    cache: Option<PathBuf>,
    /// Use a local DB instead of fetching over SSH
    #[arg(long)]
    db: Option<PathBuf>,
    /// How many days back to sync
    #[arg(long, default_value_t = 14)]
    days: u64,
    /// Replace values already in the notes, even when they are higher
    #[arg(long)]
    overwrite: bool,
    #[arg(long)]
    dry_run: bool,
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn fetch_db(args: &Args, cache: &Path) -> Result<()> {
    fs::create_dir_all(cache.parent().unwrap())?;
    let tmp = cache.with_extension("tmp");
    // `cat` over ssh instead of scp: KOReader's dropbear ships without sftp-server.
    let out = Command::new("ssh")
        .args(["-p", &args.port.to_string()])
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
        .args(["-o", "StrictHostKeyChecking=accept-new"])
        .arg(format!("{}@{}", args.user, args.host))
        .arg(format!("cat '{}'", args.remote_db))
        .stdout(fs::File::create(&tmp)?)
        .stderr(Stdio::piped())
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
fn set_read(text: &str, minutes: i64, overwrite: bool) -> (Option<String>, Outcome) {
    let value = format!("{minutes} minutes");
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
                    Some(_) => {}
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
    (Some(new), Outcome::Set(value))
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

    let since = Local::now().date_naive() - Days::new(args.days.saturating_sub(1));
    let stats = minutes_per_day(&db, since)?;
    if stats.is_empty() {
        println!("No reading recorded since {since}.");
        return Ok(());
    }

    for (day, minutes) in &stats {
        let note = vault.join(format!("{day}.md"));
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
    fn raises_lower_value() {
        let note = NOTE.replace("read:\n", "read: 15 minutes\n");
        assert!(set_read(&note, 36, false).0.unwrap().contains("read: 36 minutes"));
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
    fn adds_missing_field() {
        let (new, _) = set_read("---\na: 1\n---\nbody", 5, false);
        assert_eq!(new.unwrap(), "---\na: 1\nread: 5 minutes\n---\nbody");
    }
}
