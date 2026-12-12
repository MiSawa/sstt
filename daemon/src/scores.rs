//! What the user committed, kept per transcription name to order the transcriptions of equal priority.
//!
//! This follows zoxide's ranking (github.com/ajeetdsouza/zoxide), read in `src/db/mod.rs`, `src/db/dir.rs`,
//! `src/cmd/add.rs` and `src/config.rs`:
//!
//! - Per access, `cmd/add.rs` calls `Database::add_update(path, 1.0, now)`: the rank of the directory grows by 1
//!   and its `last_accessed` becomes now.
//! - Right after, `Database::age(max_age)` sums every rank. If the sum is at most `max_age` (`_ZO_MAXAGE`, 10 000 by
//!   default, `config::maxage`) nothing happens. Otherwise every rank is multiplied by `0.9 * max_age / total`, so
//!   the sum becomes 90 % of the limit, and entries whose rank falls under 1 are removed.
//! - `Dir::score(now)` is what a query ranks by: the rank times 4, 2, 0.5 or 0.25 when the last access was under an
//!   hour, a day, a week or longer ago. This multiplier makes a few recent accesses reorder the list.
//!
//! sstt takes the add and the aging, and leaves out the multiplier and the removal of low entries. Aging scales
//! every score alike, so it never reorders two names; only a name's own commits do, and a few of them cannot catch
//! up with a total that was built over many.
//!
//! The file holds a name, a score and the time of the last commit for each transcription, and nothing the user said.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

/// The sum of all scores may not stay above this; going over it scales every score down to 0.9 of it.
pub const CAP: f64 = 14.0;

/// From a state where one transcription has always won, another needs this many commits in a row to come first,
/// and one fewer never does.
#[cfg(test)]
pub const FLIP_COMMITS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Entry {
    score: f64,
    last_chosen: u64,
}

#[derive(Debug, Default, PartialEq)]
struct Scores {
    entries: BTreeMap<String, Entry>,
}

impl Scores {
    fn score(&self, name: &str) -> f64 {
        self.entries.get(name).map_or(0.0, |e| e.score)
    }

    /// Each name gets 1 and the sum is brought back under the cap.
    pub fn credit(&mut self, names: &[String], now: u64) {
        for name in names {
            let entry = self.entries.entry(name.clone()).or_insert(Entry {
                score: 0.0,
                last_chosen: now,
            });
            entry.score += 1.0;
            entry.last_chosen = now;
        }
        let total: f64 = self.entries.values().map(|e| e.score).sum();
        if total > CAP {
            let factor = 0.9 * CAP / total;
            for entry in self.entries.values_mut() {
                entry.score *= factor;
            }
        }
    }

    /// A missing file is the empty scores; a file that cannot be read or parsed is too, with one warning.
    pub fn load(path: &Path) -> Self {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                log::warn!(
                    "reading {} failed, scores start from zero: {e}",
                    path.display()
                );
                return Self::default();
            }
        };
        match serde_json::from_str::<BTreeMap<String, Entry>>(&text) {
            Ok(entries)
                if entries
                    .values()
                    .all(|e| e.score.is_finite() && e.score >= 0.0) =>
            {
                Self { entries }
            }
            Ok(_) => {
                log::warn!(
                    "{} holds an invalid score, scores start from zero",
                    path.display()
                );
                Self::default()
            }
            Err(e) => {
                log::warn!(
                    "parsing {} failed, scores start from zero: {e}",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// Writes a temporary file beside the target and renames it over, so a crash leaves the old file or the new one.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let temp = path.with_extension("json.tmp");
        let result = (|| {
            let mut file = File::create(&temp)?;
            file.write_all(&serde_json::to_vec_pretty(&self.entries)?)?;
            file.sync_all()?;
            fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

/// The scores and the file they are kept in; every commit is saved at once.
pub struct Store {
    scores: Scores,
    path: PathBuf,
}

impl Store {
    pub fn load(path: PathBuf) -> Self {
        Self {
            scores: Scores::load(&path),
            path,
        }
    }

    pub fn score(&self, name: &str) -> f64 {
        self.scores.score(name)
    }

    pub fn credit(&mut self, names: &[String]) {
        self.scores.credit(names, now());
        if let Err(e) = self.scores.save(&self.path) {
            log::warn!("saving {} failed: {e}", self.path.display());
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn default_path() -> PathBuf {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    state_dir(var("SSTT_STATE_DIR"), var("XDG_STATE_HOME"), var("HOME")).join("scores.json")
}

fn state_dir(sstt: Option<PathBuf>, xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    sstt.filter(|p| p.is_absolute()).unwrap_or_else(|| {
        xdg.filter(|p| p.is_absolute())
            .or_else(|| home.map(|h| h.join(".local/state")))
            .unwrap_or_default()
            .join("sstt")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn saturated_on_a() -> Scores {
        let mut scores = Scores::default();
        for _ in 0..1000 {
            scores.credit(&names(&["a"]), 1);
        }
        scores
    }

    fn commits_until_b_leads(mut scores: Scores) -> u32 {
        let mut commits = 0;
        while scores.score("b") <= scores.score("a") {
            scores.credit(&names(&["b"]), 2);
            commits += 1;
        }
        commits
    }

    #[test]
    fn from_a_saturated_state_the_flip_takes_exactly_the_stated_number_of_commits() {
        let mut scores = saturated_on_a();
        for _ in 0..FLIP_COMMITS - 1 {
            scores.credit(&names(&["b"]), 2);
        }
        assert!(scores.score("b") < scores.score("a"), "{scores:?}");
        scores.credit(&names(&["b"]), 2);
        assert!(scores.score("b") > scores.score("a"), "{scores:?}");
        assert_eq!(commits_until_b_leads(saturated_on_a()), FLIP_COMMITS);
    }

    #[test]
    fn the_flip_count_holds_wherever_the_saturated_total_sits_between_the_aged_and_the_capped_one()
    {
        for start in 0..=20 {
            let a = 0.9 * CAP + 0.1 * CAP * f64::from(start) / 20.0;
            let mut scores = Scores::default();
            scores.entries.insert(
                "a".into(),
                Entry {
                    score: a,
                    last_chosen: 1,
                },
            );
            let commits = commits_until_b_leads(scores);
            assert_eq!(commits, FLIP_COMMITS, "start {start}");
        }
    }

    #[test]
    fn from_an_empty_state_one_commit_leads_and_a_tie_keeps_the_config_order() {
        let mut scores = Scores::default();
        assert_eq!(scores.score("a"), scores.score("b"));
        scores.credit(&names(&["b"]), 1);
        assert!(scores.score("b") > scores.score("a"));
        scores.credit(&names(&["a"]), 2);
        assert_eq!(scores.score("a"), scores.score("b"));
    }

    #[test]
    fn a_commit_credits_every_name_that_gave_the_text_and_aging_keeps_the_sum_under_the_cap() {
        let mut scores = Scores::default();
        for _ in 0..200 {
            scores.credit(&names(&["a", "b"]), 1);
        }
        let total = scores.score("a") + scores.score("b");
        assert!(total <= CAP && total > 0.9 * CAP - 2.0, "{total}");
        assert_eq!(scores.score("a"), scores.score("b"));
    }

    #[test]
    fn aging_keeps_every_entry_however_small() {
        let mut scores = saturated_on_a();
        scores.credit(&names(&["b"]), 2);
        for _ in 0..1000 {
            scores.credit(&names(&["a"]), 3);
        }
        assert!(scores.score("b") > 0.0);
    }

    #[test]
    fn the_serialized_form_has_only_names_scores_and_times() {
        let mut scores = Scores::default();
        scores.credit(&names(&["qwen", "mock"]), 1_700_000_000);
        let value: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec_pretty(&scores.entries).unwrap()).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.keys().collect::<Vec<_>>(), ["mock", "qwen"]);
        for entry in object.values() {
            let mut keys: Vec<_> = entry.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["last_chosen", "score"]);
            assert_eq!(entry["last_chosen"], 1_700_000_000u64);
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sstt-scores-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn saving_creates_the_directory_and_loading_reads_the_same_scores_back() {
        let dir = scratch("roundtrip");
        let path = dir.join("nested/scores.json");
        let mut scores = Scores::default();
        scores.credit(&names(&["a", "b"]), 5);
        scores.credit(&names(&["b"]), 6);
        scores.save(&path).unwrap();
        assert_eq!(Scores::load(&path), scores);
        let left: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["scores.json"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_unreadable_or_invalid_file_starts_from_zero() {
        let dir = scratch("broken");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(Scores::load(&dir.join("none.json")), Scores::default());
        for (name, text) in [
            ("torn.json", "{\"a\": {\"score\": 1.0, \"last_cho"),
            ("shape.json", "[1, 2]"),
            (
                "negative.json",
                "{\"a\": {\"score\": -1.0, \"last_chosen\": 1}}",
            ),
        ] {
            fs::write(dir.join(name), text).unwrap();
            assert_eq!(Scores::load(&dir.join(name)), Scores::default(), "{name}");
        }
        assert_eq!(Scores::load(&dir), Scores::default());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_save_leaves_the_old_file() {
        let dir = scratch("failed");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scores.json");
        let mut scores = Scores::default();
        scores.credit(&names(&["a"]), 1);
        scores.save(&path).unwrap();
        fs::create_dir(path.with_extension("json.tmp")).unwrap();
        scores.credit(&names(&["a"]), 2);
        assert!(scores.save(&path).is_err());
        assert_eq!(Scores::load(&path).score("a"), 1.0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_state_dir_prefers_sstt_then_xdg_then_home_and_ignores_relative_values() {
        let p = |s: &str| Some(PathBuf::from(s));
        assert_eq!(state_dir(p("/s"), p("/x"), p("/h")), PathBuf::from("/s"));
        assert_eq!(state_dir(None, p("/x"), p("/h")), PathBuf::from("/x/sstt"));
        assert_eq!(
            state_dir(None, None, p("/h")),
            PathBuf::from("/h/.local/state/sstt")
        );
        assert_eq!(state_dir(p("s"), p("/x"), None), PathBuf::from("/x/sstt"));
        assert_eq!(
            state_dir(p("s"), p("x"), p("/h")),
            PathBuf::from("/h/.local/state/sstt")
        );
    }
}
