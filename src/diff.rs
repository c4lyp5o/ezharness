//! Line diffs for showing edits (Myers' algorithm on the changed middle,
//! after trimming the common prefix and suffix).

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffLine {
    Ctx { old: usize, new: usize, text: String },
    Del { old: usize, text: String },
    Add { new: usize, text: String },
    /// Skipped unchanged lines between hunks (or a truncation marker).
    Gap(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Eq,
    Del,
    Ins,
}

/// Largest edit distance we search before giving up and showing the whole
/// changed middle as removed + added.
const MAX_D: usize = 1500;

fn myers(a: &[&str], b: &[&str]) -> Option<Vec<Op>> {
    let n = a.len() as isize;
    let m = b.len() as isize;
    let max = (n + m) as usize;
    if max == 0 {
        return Some(vec![]);
    }
    let off = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    // trace[d] holds v[-(d+1)..=d+1] as it was before step d.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = false;
    'outer: for d in 0..=max.min(MAX_D) as isize {
        let lo = (off - d - 1) as usize;
        let hi = (off + d + 1) as usize;
        trace.push(v[lo..=hi].to_vec());
        let mut k = -d;
        while k <= d {
            let i = (off + k) as usize;
            let mut x = if k == -d || (k != d && v[i - 1] < v[i + 1]) { v[i + 1] } else { v[i - 1] + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[i] = x;
            if x >= n && y >= m {
                found = true;
                break 'outer;
            }
            k += 2;
        }
    }
    if !found {
        return None;
    }
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize).rev() {
        let t = &trace[d as usize];
        let get = |k: isize| t[(k + d + 1) as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && get(k - 1) < get(k + 1)) { k + 1 } else { k - 1 };
        let prev_x = get(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            ops.push(Op::Eq);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            ops.push(if x == prev_x { Op::Ins } else { Op::Del });
        }
        x = prev_x;
        y = prev_y;
    }
    ops.reverse();
    Some(ops)
}

/// Diff `old` → `new` as hunks with `context` unchanged lines around each
/// change, at most `max_lines` lines long.
pub fn diff(old: &str, new: &str, context: usize, max_lines: usize) -> Vec<DiffLine> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf] {
        suf += 1;
    }
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let mid = myers(am, bm).unwrap_or_else(|| {
        let mut v = vec![Op::Del; am.len()];
        v.extend(std::iter::repeat_n(Op::Ins, bm.len()));
        v
    });
    let mut ops: Vec<Op> = vec![Op::Eq; pre];
    ops.extend(mid);
    ops.extend(std::iter::repeat_n(Op::Eq, suf));

    // Walk the script, keeping changed lines plus `context` around them.
    let mut full: Vec<(Op, usize, usize)> = Vec::with_capacity(ops.len());
    let (mut i, mut j) = (0usize, 0usize);
    for op in ops {
        full.push((op, i, j));
        match op {
            Op::Eq => {
                i += 1;
                j += 1;
            }
            Op::Del => i += 1,
            Op::Ins => j += 1,
        }
    }
    let changed: Vec<usize> = full.iter().enumerate().filter(|(_, (op, _, _))| *op != Op::Eq).map(|(k, _)| k).collect();
    if changed.is_empty() {
        return vec![];
    }
    let mut keep = vec![false; full.len()];
    for &c in &changed {
        let lo = c.saturating_sub(context);
        let hi = (c + context).min(full.len() - 1);
        for k in keep.iter_mut().take(hi + 1).skip(lo) {
            *k = true;
        }
    }
    let mut out = Vec::new();
    let mut last_kept: Option<usize> = None;
    for (k, &(op, oi, nj)) in full.iter().enumerate() {
        if !keep[k] {
            continue;
        }
        if let Some(l) = last_kept {
            if k > l + 1 {
                out.push(DiffLine::Gap(format!("{} unchanged lines", k - l - 1)));
            }
        } else if k > 0 {
            out.push(DiffLine::Gap(format!("{k} unchanged lines")));
        }
        last_kept = Some(k);
        out.push(match op {
            Op::Eq => DiffLine::Ctx { old: oi + 1, new: nj + 1, text: a[oi].to_string() },
            Op::Del => DiffLine::Del { old: oi + 1, text: a[oi].to_string() },
            Op::Ins => DiffLine::Add { new: nj + 1, text: b[nj].to_string() },
        });
        if out.len() >= max_lines {
            let rest = full.len() - k - 1;
            if rest > 0 {
                let (adds, dels) = stats_ops(&full[k + 1..]);
                out.push(DiffLine::Gap(format!("… diff truncated (+{adds} −{dels} more)")));
            }
            return out;
        }
    }
    out
}

fn stats_ops(ops: &[(Op, usize, usize)]) -> (usize, usize) {
    let adds = ops.iter().filter(|o| o.0 == Op::Ins).count();
    let dels = ops.iter().filter(|o| o.0 == Op::Del).count();
    (adds, dels)
}

/// (+added, −removed) lines between two texts.
pub fn counts(old: &str, new: &str) -> (usize, usize) {
    let d = diff(old, new, 0, usize::MAX);
    let adds = d.iter().filter(|l| matches!(l, DiffLine::Add { .. })).count();
    let dels = d.iter().filter(|l| matches!(l, DiffLine::Del { .. })).count();
    (adds, dels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(old: &str, d: &[DiffLine]) -> Vec<String> {
        // Rebuild "new" from a full-context diff to check correctness.
        let _ = old;
        d.iter()
            .filter_map(|l| match l {
                DiffLine::Ctx { text, .. } | DiffLine::Add { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn simple_change() {
        let d = diff("a\nb\nc\n", "a\nB\nc\n", 1, 100);
        assert_eq!(
            d,
            vec![
                DiffLine::Ctx { old: 1, new: 1, text: "a".into() },
                DiffLine::Del { old: 2, text: "b".into() },
                DiffLine::Add { new: 2, text: "B".into() },
                DiffLine::Ctx { old: 3, new: 3, text: "c".into() },
            ]
        );
        assert_eq!(counts("a\nb\nc\n", "a\nB\nc\n"), (1, 1));
    }

    #[test]
    fn full_context_reconstructs_new() {
        let old = "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n";
        let new = "fn a() {}\nfn x() {}\nfn c() {}\nfn d2() {}\nfn e() {}\n";
        let d = diff(old, new, usize::MAX / 2, usize::MAX);
        assert_eq!(apply(old, &d), new.lines().map(String::from).collect::<Vec<_>>());
    }

    #[test]
    fn hunks_get_gaps_and_truncation() {
        let old: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let new = old.replace("line 10\n", "LINE 10\n").replace("line 80\n", "LINE 80\n");
        let d = diff(&old, &new, 2, 1000);
        assert!(d.iter().any(|l| matches!(l, DiffLine::Gap(t) if t.contains("unchanged"))));
        assert_eq!(counts(&old, &new), (2, 2));
        let short = diff(&old, &new, 2, 3);
        assert!(matches!(short.last(), Some(DiffLine::Gap(t)) if t.contains("truncated")));
    }

    #[test]
    fn creation_and_identity() {
        assert_eq!(counts("", "a\nb\n"), (2, 0));
        assert!(diff("same\n", "same\n", 3, 10).is_empty());
    }
}
