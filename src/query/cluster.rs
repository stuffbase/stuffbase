//! Divisive clustering with replayable boxes. Each split separates two
//! *stored* values on one axis, so the AND of a leaf's inclusive bounds
//! excludes every sibling, even when timestamp order differs from SQL order.
use anyhow::{bail, ensure, Context, Result};
use chrono::NaiveDate;
use rusqlite::types::Value as Sql;
use std::cmp::Ordering;
use std::collections::BTreeMap;

// Do not let the caller's pagination change the partitioning. Each query
// starts with its real discrete groups, then spends at most 15 extra cuts.
pub(super) const PAGE: usize = 40;
const EXTRA_CUTS: usize = 15;
const MIN_REDUCTION: f64 = 0.15;

// A clock, a month/day without a year and a dated timestamp are not points
// on one timeline. Separate only contiguous runs in storage order: e.g.
// 20:00 may sort BETWEEN 2010 and 2100. A single [2010,2100] range would
// otherwise silently pick up the clock on drill-down.
fn runs(points: &[Vec<Sql>]) -> Result<Vec<Vec<usize>>> {
    let Some(first) = points.first() else {
        return Ok(Vec::new());
    };
    ensure!(
        first.len() <= super::MAX_GROUPS && points.iter().all(|row| row.len() == first.len()),
        "inconsistent cluster dimensions"
    );
    let mut labels = vec![[0u8; super::MAX_GROUPS]; points.len()];
    for axis in 0..first.len() {
        // SQL order is determined first by the first two bytes, then by
        // whether byte three is a digit (year) or a colon (clock).
        let shape = |s: &str| -> Result<([u8; 2], bool)> {
            let [a, b, c, ..] = *s.as_bytes() else {
                bail!("invalid DateTime");
            };
            Ok(([a, b], c == b':'))
        };
        let mut kinds = BTreeMap::new();
        for (i, row) in points.iter().enumerate() {
            match &row[axis] {
                Sql::Null => labels[i][axis] = u8::MAX,
                Sql::Text(t) => {
                    kinds.insert(shape(t)?, 0u8);
                }
                _ => {}
            }
        }
        let mut previous = None;
        let mut run = 0u8;
        for ((prefix, clock), label) in &mut kinds {
            let kind = (*prefix == *b"--", *clock);
            if previous.is_some_and(|k| k != kind) {
                run = run.checked_add(1).context("invalid DateTime")?;
            }
            previous = Some(kind);
            *label = run;
        }
        if run != 0 {
            for (i, row) in points.iter().enumerate() {
                if let Sql::Text(t) = &row[axis] {
                    labels[i][axis] = kinds[&shape(t)?];
                }
            }
        }
    }
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (i, label) in labels.into_iter().enumerate() {
        groups.entry(label).or_default().push(i);
    }
    Ok(groups.into_values().collect())
}

// Immutable per-run coordinates: normalise once, not after every cut.
struct Space<'a> {
    rows: Vec<usize>,
    owners: &'a [i64],
    axes: Vec<Axis<'a>>,
}

struct Leaf {
    ids: Vec<usize>,
    next: Option<(f64, usize)>,
}

impl Space<'_> {
    fn offer(&self, mut ids: Vec<usize>) -> Leaf {
        let next = self.candidate(&mut ids);
        Leaf { ids, next }
    }

    fn candidate(&self, ids: &mut [usize]) -> Option<(f64, usize)> {
        if ids.len() <= PAGE || self.axes.is_empty() {
            return None;
        }
        let distinct = |ids: &[usize]| {
            ids.iter()
                .map(|&i| self.owners[self.rows[i]])
                .collect::<std::collections::HashSet<_>>()
                .len()
        };
        let n = distinct(ids);
        if n <= PAGE {
            return None;
        }
        let cut = best_cut(&self.axes, ids)?;
        let a = &self.axes[cut.axis];
        if cut.axis + 1 != self.axes.len() {
            ids.select_nth_unstable_by(cut.at, |&i, &j| {
                compare(a.raw[i], a.raw[j]).then(i.cmp(&j))
            });
        }
        // Multiple projections from the same owner can occur on both sides.
        let (left, right) = ids.split_at(cut.at);
        if left.len() >= n && right.len() >= n && distinct(left) == n && distinct(right) == n {
            return None;
        }
        Some((n as f64 * cut.reduction, cut.at))
    }
}

// One output per input partition, in the same order. Keep terminal runs out
// of the candidate list, so many small discrete groups cannot multiply work.
pub(super) fn split<'a>(
    partitions: impl IntoIterator<Item = (&'a [Vec<Sql>], &'a [i64])>,
) -> Result<Vec<Vec<Vec<usize>>>> {
    let mut result = Vec::new();
    let mut active = Vec::new();
    for (points, owners) in partitions {
        ensure!(points.len() == owners.len(), "inconsistent cluster owners");
        let mut buckets = Vec::new();
        for rows in runs(points)? {
            if rows.len() <= PAGE {
                buckets.push(vec![rows]);
                continue;
            }
            let mut axes = Vec::new();
            for (column, first) in points[rows[0]].iter().enumerate() {
                if *first == Sql::Null {
                    continue;
                }
                let raw: Vec<_> = rows.iter().map(|&i| &points[i][column]).collect();
                if raw.iter().any(|v| *v != first) {
                    axes.push(Axis::new(raw)?);
                }
            }
            let space = Space { rows, owners, axes };
            let root = space.offer((0..space.rows.len()).collect());
            if root.next.is_some() {
                active.push((result.len(), buckets.len(), space, vec![root]));
                buckets.push(Vec::new());
            } else {
                buckets.push(vec![space.rows]);
            }
        }
        result.push(buckets);
    }
    // At most 15 scans; scores of untouched leaves are never recomputed.
    for _ in 0..EXTRA_CUTS {
        let mut winner = None;
        for (i, (_, _, _, leaves)) in active.iter().enumerate() {
            for (j, leaf) in leaves.iter().enumerate() {
                if let Some((score, at)) = leaf.next {
                    if winner.is_none_or(|(best, _, _, _)| score > best) {
                        winner = Some((score, i, j, at));
                    }
                }
            }
        }
        let Some((_, i, j, at)) = winner else { break };
        let (_, _, space, leaves) = &mut active[i];
        let mut left = std::mem::take(&mut leaves[j].ids);
        let right = left.split_off(at);
        leaves[j] = space.offer(left);
        leaves.insert(j + 1, space.offer(right));
    }
    for (p, k, space, leaves) in active {
        result[p][k] = leaves
            .into_iter()
            .map(|leaf| leaf.ids.into_iter().map(|i| space.rows[i]).collect())
            .collect();
    }
    Ok(result
        .into_iter()
        .map(|runs| runs.into_iter().flatten().collect())
        .collect())
}

fn compare(a: &Sql, b: &Sql) -> Ordering {
    match (a, b) {
        (Sql::Null, Sql::Null) => Ordering::Equal,
        (Sql::Null, _) => Ordering::Less,
        (_, Sql::Null) => Ordering::Greater,
        (Sql::Integer(x), Sql::Integer(y)) => x.cmp(y),
        (Sql::Text(x), Sql::Text(y)) => x.cmp(y),
        (Sql::Integer(_), _) => Ordering::Less,
        _ => Ordering::Greater,
    }
}

struct Axis<'a> {
    raw: Vec<&'a Sql>,
    metric: Vec<f64>,
}

impl<'a> Axis<'a> {
    fn new(raw: Vec<&'a Sql>) -> Result<Self> {
        let mut values = Vec::with_capacity(raw.len());
        for v in &raw {
            values.push(match (raw[0], v) {
                (Sql::Integer(_), Sql::Integer(x)) if *x >= 0 => i128::from(*x),
                (Sql::Text(_), Sql::Text(s)) => instant(s)?,
                _ => bail!("invalid continuous field"),
            });
        }
        // Subtract before converting, preserving tiny local differences even
        // at i64::MAX or in a distant year. Refit only on the next drill.
        let lo = *values.iter().min().unwrap();
        let span = (*values.iter().max().unwrap() - lo).max(1) as f64;
        let metric = values.into_iter().map(|x| (x - lo) as f64 / span).collect();
        Ok(Self { raw, metric })
    }
}

struct Cut {
    axis: usize,
    at: usize,
    reduction: f64,
}

fn best_cut(axes: &[Axis], ids: &mut [usize]) -> Option<Cut> {
    let n = ids.len();
    let means: Vec<_> = axes
        .iter()
        .map(|a| {
            // A leaf of identical instants may have several representations.
            // Center before summation so their scatter stays exactly zero.
            let base = a.metric[ids[0]];
            base + ids.iter().map(|&i| a.metric[i] - base).sum::<f64>() / n as f64
        })
        .collect();
    let scatter: f64 = axes
        .iter()
        .zip(&means)
        .map(|(a, mu)| ids.iter().map(|&i| (a.metric[i] - mu).powi(2)).sum::<f64>())
        .sum();
    if scatter <= 0.0 {
        return None;
    }
    let mut best: Option<Cut> = None;
    let mut prefix = vec![0.0; axes.len()];
    for (axis, a) in axes.iter().enumerate() {
        ids.sort_unstable_by(|&i, &j| compare(a.raw[i], a.raw[j]).then(i.cmp(&j)));
        prefix.fill(0.0);
        for at in 1..n {
            let i = ids[at - 1];
            for ((sum, x), mean) in prefix.iter_mut().zip(axes).zip(&means) {
                *sum += x.metric[i] - mean;
            }
            if a.raw[i] == a.raw[ids[at]] {
                continue;
            }
            // Reduction in total within-cluster squared error over ALL axes:
            // ||sum_left(x - mean)||² * (1/n_left + 1/n_right).
            let gain = prefix.iter().map(|s| s * s).sum::<f64>()
                * (1.0 / at as f64 + 1.0 / (n - at) as f64);
            let reduction = (gain / scatter).min(1.0);
            if best.as_ref().is_none_or(|b| {
                reduction > b.reduction
                    || (reduction == b.reduction && at.abs_diff(n - at) < b.at.abs_diff(n - b.at))
            }) {
                best = Some(Cut {
                    axis,
                    at,
                    reduction,
                });
            }
        }
    }
    best.filter(|c| c.reduction >= MIN_REDUCTION)
}

// Never a filter value. Partial dates use the beginning of their period;
// yearless dates and standalone clocks use a common leap year. A local clock
// stays as written; only an explicit offset changes the seconds.
pub(super) fn timestamp(s: &str) -> Result<(i64, &str)> {
    ensure!(crate::date_time(s), "invalid DateTime");
    let (date, clock) = match s.split_once('T') {
        Some(parts) => parts,
        None if s.contains(':') => ("2000-01-01", s),
        None => (s, "00:00"),
    };
    let full = match date.len() {
        4 => format!("{date}-01-01"),
        7 if date.starts_with("--") => format!("2000-{}", &date[2..]),
        7 => format!("{date}-01"),
        _ => date.to_owned(),
    };
    let day = NaiveDate::parse_from_str(&full, "%Y-%m-%d")?;
    let hm = |t: &str| -> Result<i64> {
        Ok(t[..2].parse::<i64>()? * 3600 + t[3..5].parse::<i64>()? * 60)
    };
    let (time, offset) = match clock.split_once(['+', '-']) {
        Some((t, z)) => (t, if clock.contains('-') { -hm(z)? } else { hm(z)? }),
        None => (clock.trim_end_matches('Z'), 0),
    };
    let (time, frac) = time.split_once('.').unwrap_or((time, ""));
    let seconds = day.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp()
        + hm(time)?
        + time.get(6..).unwrap_or("0").parse::<i64>()?
        - offset;
    Ok((seconds, frac))
}

// Keep 24 decimal places within i128; longer tails remain exact in raw cuts.
fn instant(s: &str) -> Result<i128> {
    let (seconds, frac) = timestamp(s)?;
    let mut ticks = i128::from(seconds);
    for digit in frac.bytes().chain(std::iter::repeat(b'0')).take(24) {
        ticks = ticks * 10 + i128::from(digit - b'0');
    }
    Ok(ticks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Sql::{Integer as I, Null, Text};

    // Reconstruct each leaf from inclusive SQL-order bounds, checking both
    // directions against the entire parent (not just siblings).
    fn replay(points: &[Vec<Sql>]) -> Vec<Vec<usize>> {
        let owners: Vec<_> = (0..points.len() as i64).collect();
        let mut groups = split([(points, owners.as_slice())]).unwrap().pop().unwrap();
        for group in &mut groups {
            group.sort_unstable();
            let bounds: Vec<_> = (0..points[0].len())
                .map(|d| {
                    let values = group.iter().map(|&i| &points[i][d]);
                    (
                        values.clone().min_by(|a, b| compare(a, b)).unwrap(),
                        values.max_by(|a, b| compare(a, b)).unwrap(),
                    )
                })
                .collect();
            let matches: Vec<_> = (0..points.len())
                .filter(|&i| {
                    points[i].iter().zip(&bounds).all(|(v, &(lo, hi))| {
                        if lo == &Null || v == &Null {
                            lo == v && hi == v
                        } else {
                            !compare(v, lo).is_lt() && !compare(v, hi).is_gt()
                        }
                    })
                })
                .collect();
            assert_eq!(*group, matches);
        }
        let mut all: Vec<_> = groups.iter().flatten().copied().collect();
        all.sort_unstable();
        assert_eq!(all, (0..points.len()).collect::<Vec<_>>());
        groups.sort();
        groups
    }

    #[test]
    fn diagonal_cut_is_not_either_marginal_optimum() {
        let x = [0, 1, 2, 3, 5, 11].map(I);
        let y = [0, 1, 5, 6, 9, 11].map(I);
        let axes = [&x, &y].map(|v| Axis::new(v.iter().collect()).unwrap());
        let cut = |a: &[Axis]| best_cut(a, &mut [0, 1, 2, 3, 4, 5]).unwrap().at;
        assert_eq!((cut(&axes[..1]), cut(&axes[1..]), cut(&axes)), (5, 2, 4));
        let mut points: Vec<_> = x
            .into_iter()
            .zip(y)
            .map(|(a, b)| vec![a, b])
            .cycle()
            .take(60)
            .collect();
        let groups = replay(&points);
        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups[1],
            (0..60).filter(|i| i % 6 >= 4).collect::<Vec<_>>()
        );
        for row in &mut points {
            row.reverse();
        }
        assert_eq!(groups, replay(&points));
    }

    #[test]
    fn masks_duplicates_and_terminal_groups() {
        assert!(replay(&[]).is_empty());
        assert_eq!(replay(&[vec![], vec![]]), [vec![0, 1]]);
        let points = [
            vec![Null, Null],
            vec![I(0), Null],
            vec![Null, I(0)],
            vec![I(0), I(0)],
            vec![I(0), Null],
            vec![I(5), Null],
            vec![Null, Null],
        ];
        assert_eq!(
            replay(&points),
            [vec![0, 6], vec![1, 4, 5], vec![2], vec![3]]
        );
        assert_eq!(replay(&vec![vec![I(5), I(7)]; 20]).len(), 1);
    }

    #[test]
    fn dense_extremes_refit_only_inside_clicked_cluster() {
        let mut points: Vec<_> = (0..64).map(|i| vec![I(i64::MAX - i), I(i / 4)]).collect();
        let dense = replay(&points);
        assert_eq!(dense.len(), 2);
        let clicked: Vec<_> = dense[0].iter().map(|&i| points[i].clone()).collect();
        assert_eq!(replay(&clicked).len(), 1);
        for row in &mut points {
            row.pop();
        }
        assert_eq!(replay(&points)[0].len(), 32);
        points.push(vec![I(0)]);
        assert_eq!(replay(&points), [(0..64).collect::<Vec<_>>(), vec![64]]);
    }

    #[test]
    fn identical_instants_inside_a_larger_partition_do_not_gain_from_rounding() {
        let raw = ["2001", "2002", "2002-01", "2002-01-01", "2004"].map(|v| Text(v.to_string()));
        let axis = Axis::new(raw.iter().collect()).unwrap();
        let mut ids: Vec<_> = (1..=3).cycle().take(90).collect();
        assert!(best_cut(&[axis], &mut ids).is_none());
    }

    #[test]
    fn elapsed_time_handles_gaps_offsets_and_subseconds() {
        assert_eq!(instant("--02-29").unwrap(), instant("2000-02-29").unwrap());
        assert_eq!(instant("01:00-01:30").unwrap(), instant("02:30Z").unwrap());
        assert_eq!(
            instant("2024-02-29T23:00:03.25-02:00").unwrap(),
            instant("2024-03-01T09:00:03.250+08:00").unwrap()
        );
        let dates = |ss: &[&str]| {
            ss.iter()
                .map(|s| vec![Text((*s).into())])
                .collect::<Vec<_>>()
        };
        let points = dates(&[
            "1999-12-31",
            "2000",
            "2010-01",
            "2010-01-02",
            "2020",
            "2020-01",
        ]);
        assert_eq!(
            replay(&points.iter().cycle().take(120).cloned().collect::<Vec<_>>()).len(),
            3
        );
        let points = dates(&[
            "9999-01-01T00:00:00.000000000001Z",
            "9999-01-01T00:00:00.000000000002Z",
            "9999-01-01T00:00:00.000000000003Z",
            "9999-01-01T00:00:00.000000009Z",
        ]);
        assert_eq!(
            replay(&points.iter().cycle().take(48).cloned().collect::<Vec<_>>())[0].len(),
            36
        );
        let points = dates(&["00:00", "00:00Z", "01:00+01:00", "02:00+02:00"]);
        assert_eq!(
            replay(&points.iter().cycle().take(60).cloned().collect::<Vec<_>>()).len(),
            1
        );
        replay(&dates(&["1950", "20:00", "2100", "23:15", "2400"]));
        replay(&dates(&[
            "--02-29",
            "1999",
            "20:01",
            "2020",
            "21:00+09:00",
            "21:00-10:00",
        ]));
    }
}
