use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Match quality only. Callers break ties by kind, app usage and stable order.
pub fn score(query: &str, text: &str) -> Option<usize> {
    let q = query.trim().to_lowercase();
    let text = text.to_lowercase();
    let words = || {
        text.split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| !word.is_empty())
    };
    if q.is_empty() || q == text {
        Some(0)
    } else if text.starts_with(&q) {
        Some(1)
    } else if words().any(|word| word.starts_with(&q)) {
        Some(2)
    } else if q.chars().nth(1).is_some()
        && words()
            .filter_map(|word| word.chars().next())
            .collect::<String>()
            .starts_with(&q)
    {
        Some(3)
    } else if text.contains(&q) {
        Some(4)
    } else if q.split_whitespace().all(|part| text.contains(part)) {
        Some(5)
    } else {
        let chars: Vec<_> = q.chars().take(33).collect();
        ((4..=32).contains(&chars.len()) && words().any(|word| one_edit(&chars, word))).then_some(6)
    }
}

/// One insertion, deletion, substitution or adjacent transposition.
fn one_edit(query: &[char], word: &str) -> bool {
    let chars: Vec<_> = word.chars().take(query.len() + 2).collect();
    let (short, long) = if chars.len() > query.len() {
        (query, chars.as_slice())
    } else {
        (chars.as_slice(), query)
    };
    if long.len() > short.len() + 1 {
        return false;
    }
    let i = short.iter().zip(long).take_while(|(a, b)| a == b).count();
    if short.len() != long.len() {
        return short[i..] == long[i + 1..];
    }
    i == short.len()
        || short[i + 1..] == long[i + 1..]
        || (i + 1 < short.len()
            && short[i] == long[i + 1]
            && short[i + 1] == long[i]
            && short[i + 2..] == long[i + 2..])
}

const LIMIT: usize = 100;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UsageHistory(BTreeMap<u64, Usage>);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Usage {
    count: u32,
    last: u64,
}

// Stable FNV-1a identifier. The file contains no literal paths or names.
fn key(id: &str) -> u64 {
    id.to_lowercase()
        .bytes()
        .fold(0xcbf29ce484222325, |hash, b| {
            (hash ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
}

fn path() -> io::Result<PathBuf> {
    crate::settings::default_settings_path()
        .map(|p| p.with_file_name("search-usage.json"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Settings directory unavailable"))
}

impl UsageHistory {
    pub fn load() -> Self {
        path()
            .and_then(std::fs::read)
            .map(|bytes| Self::decode(&bytes))
            .unwrap_or_default()
    }

    fn decode(bytes: &[u8]) -> Self {
        serde_json::from_slice::<Self>(bytes)
            .ok()
            .filter(|h| h.0.len() <= LIMIT)
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temp, serde_json::to_vec(self)?)?;
        std::fs::rename(temp, path)
    }

    pub fn rank(&self, app_id: &str) -> (u32, u64) {
        self.0
            .get(&key(app_id))
            .map(|u| (u.count, u.last))
            .unwrap_or_default()
    }

    /// Call only after a successful application launch.
    pub fn record(&mut self, app_id: &str) {
        if app_id.is_empty() {
            return;
        }
        let id = key(app_id);
        if self.0.len() >= LIMIT && !self.0.contains_key(&id) {
            if let Some((&oldest, _)) = self.0.iter().min_by_key(|(_, u)| (u.last, u.count)) {
                self.0.remove(&oldest);
            }
        }
        let usage = self.0.entry(id).or_insert(Usage { count: 0, last: 0 });
        usage.count = usage.count.saturating_add(1);
        usage.last = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_priority_and_terms() {
        for (index, name) in ["vs", "vs code", "editor vs", "Visual Studio", "1vs2"]
            .iter()
            .enumerate()
        {
            assert_eq!(score("VS", name), Some(index));
        }
        assert_eq!(score("code visual", "Visual Studio Code"), Some(5));
        assert_eq!(score("vsc", "Visual Studio Code"), Some(3));
        assert_eq!(score("editor visual", "Visual Studio Code"), None);
    }

    #[test]
    fn typo_is_bounded() {
        for q in ["chorme", "chromee", "chome", "chrame"] {
            assert_eq!(score(q, "Google Chrome"), Some(6));
        }
        assert_eq!(score("chrm", "Chrome"), None);
        assert_eq!(score("cat", "car"), None);
    }

    #[test]
    fn bounded_history_recovers_and_roundtrips_opaque_keys() {
        let mut history = UsageHistory::decode(b"broken");
        assert_eq!(history.rank("demo"), (0, 0));
        for i in 0..110 {
            history.record(&i.to_string());
        }
        history.record("private.lnk");
        history.record("PRIVATE.LNK");
        assert_eq!(history.0.len(), LIMIT);
        let json = serde_json::to_string(&history).unwrap();
        assert!(!json.contains("private"));
        assert_eq!(
            UsageHistory::decode(json.as_bytes()).rank("private.lnk").0,
            2
        );
    }
}
