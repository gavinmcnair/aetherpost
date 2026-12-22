//! `{{name}}` in a request is replaced by a variable: from the environment, or made on the spot
//! (`{{$guid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$randomInt}}`).

use std::collections::BTreeMap;
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default)]
pub struct Variables {
    values: BTreeMap<String, String>,
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_err() {
        // without a source of randomness, the clock is still different each time
        let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (n >> ((i % 16) * 8)) as u8 ^ (i as u8).wrapping_mul(131);
        }
    }
    bytes
}

fn guid() -> String {
    let mut b = random_bytes::<16>();
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Year, month and day of a day count since 1970-01-01
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

pub fn iso_timestamp(seconds: i64) -> String {
    let (y, m, d) = civil(seconds.div_euclid(86_400));
    let t = seconds.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", t / 3600, t / 60 % 60, t % 60)
}

fn dynamic(name: &str) -> Option<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    Some(match name {
        "$guid" | "$randomUUID" => guid(),
        "$timestamp" => now.to_string(),
        "$isoTimestamp" => iso_timestamp(now),
        "$randomInt" => (u16::from_le_bytes(random_bytes::<2>()) % 1001).to_string(),
        _ => return None,
    })
}

impl Variables {
    pub fn new(values: BTreeMap<String, String>) -> Variables {
        Variables { values }
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.values.insert(name.to_string(), value.to_string());
    }

    /// The text with its variables filled in, and the names that are not known (left as written)
    pub fn fill(&self, text: &str) -> (String, Vec<String>) {
        let mut out = String::with_capacity(text.len());
        let mut missing = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            let Some(end) = rest[start + 2..].find("}}") else { break };
            let name = rest[start + 2..start + 2 + end].trim();
            out.push_str(&rest[..start]);
            match self.values.get(name).cloned().or_else(|| dynamic(name)) {
                Some(value) => out.push_str(&value),
                None => {
                    out.push_str(&rest[start..start + 2 + end + 2]);
                    if !missing.iter().any(|m| m == name) {
                        missing.push(name.to_string());
                    }
                }
            }
            rest = &rest[start + 2 + end + 2..];
        }
        out.push_str(rest);
        (out, missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_known_and_reports_unknown() {
        let mut v = Variables::default();
        v.set("base", "https://api.test");
        let (text, missing) = v.fill("{{base}}/users/{{ id }}?x={{id}} {{base}}");
        assert_eq!(text, "https://api.test/users/{{ id }}?x={{id}} https://api.test");
        assert_eq!(missing, vec!["id"]);
        assert_eq!(v.fill("no braces {{ open").0, "no braces {{ open");
    }

    #[test]
    fn dynamic_values() {
        let v = Variables::default();
        let (guid, missing) = v.fill("{{$guid}}");
        assert!(missing.is_empty());
        assert_eq!(guid.len(), 36);
        assert_eq!(guid.as_bytes()[14], b'4');
        assert_ne!(guid, v.fill("{{$guid}}").0);
        assert!(v.fill("{{$timestamp}}").0.parse::<u64>().unwrap() > 1_700_000_000);
        assert!(v.fill("{{$randomInt}}").0.parse::<u32>().unwrap() <= 1000);
    }

    #[test]
    fn dates() {
        assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_timestamp(1_709_164_800 + 3661), "2024-02-29T01:01:01Z");
    }
}
