//! Lines that differ between two texts, for comparing two exchanges.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Same,
    Removed,
    Added,
}

/// The lines of both texts, in order, each marked as common, only in the first or only in the second
pub fn lines(a: &str, b: &str) -> Vec<(Kind, String)> {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    // the common start and end are not worth comparing, and big texts stay cheap
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    let mut out: Vec<(Kind, String)> = a[..start].iter().map(|l| (Kind::Same, l.to_string())).collect();
    if ma.len().saturating_mul(mb.len()) > 4_000_000 {
        out.extend(ma.iter().map(|l| (Kind::Removed, l.to_string())));
        out.extend(mb.iter().map(|l| (Kind::Added, l.to_string())));
    } else {
        // longest common subsequence
        let w = mb.len() + 1;
        let mut table = vec![0u32; (ma.len() + 1) * w];
        for i in (0..ma.len()).rev() {
            for j in (0..mb.len()).rev() {
                table[i * w + j] = if ma[i] == mb[j] { table[(i + 1) * w + j + 1] + 1 } else { table[(i + 1) * w + j].max(table[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < ma.len() || j < mb.len() {
            if i < ma.len() && j < mb.len() && ma[i] == mb[j] {
                out.push((Kind::Same, ma[i].to_string()));
                i += 1;
                j += 1;
            } else if i < ma.len() && (j == mb.len() || table[(i + 1) * w + j] >= table[i * w + j + 1]) {
                out.push((Kind::Removed, ma[i].to_string()));
                i += 1;
            } else {
                out.push((Kind::Added, mb[j].to_string()));
                j += 1;
            }
        }
    }
    out.extend(a[a.len() - end..].iter().map(|l| (Kind::Same, l.to_string())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    #[test]
    fn marks_what_differs() {
        let d = lines("a\nb\nc\nd", "a\nB\nc\nd\ne");
        let kinds: Vec<_> = d.iter().map(|(k, l)| (*k, l.as_str())).collect();
        assert_eq!(kinds, [(Same, "a"), (Removed, "b"), (Added, "B"), (Same, "c"), (Same, "d"), (Added, "e")]);
        assert!(lines("same\ntext", "same\ntext").iter().all(|(k, _)| *k == Same));
        assert_eq!(lines("", "x"), [(Added, "x".to_string())]);
    }
}
