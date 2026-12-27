//! Few measurements on a busy computer: what they say and what they do not.

pub fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    match v.len() {
        0 => f64::NAN,
        n if n % 2 == 1 => v[n / 2],
        n => (v[n / 2 - 1] + v[n / 2]) / 2.0,
    }
}

pub fn range(values: &[f64]) -> (f64, f64) {
    (values.iter().copied().fold(f64::INFINITY, f64::min), values.iter().copied().fold(0.0, f64::max))
}

/// Probability that two series differ as much as these do if there is no difference at all.
/// The exact test of Mann and Whitney: it only looks at the order, so that a single
/// measurement that was disturbed cannot decide anything.
pub fn chance(a: &[f64], b: &[f64]) -> f64 {
    let wins = |a: &[f64], b: &[f64]| -> f64 {
        a.iter().flat_map(|x| b.iter().map(move |y| if x < y { 1.0 } else if x == y { 0.5 } else { 0.0 })).sum()
    };
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return 1.0;
    }
    let middle = (n * m) as f64 / 2.0;
    let distance = (wins(a, b) - middle).abs();
    let all: Vec<f64> = a.iter().chain(b).copied().collect();
    let (mut total, mut extreme) = (0u64, 0u64);
    // Every way to pick `n` of all measurements.
    let mut pick: Vec<usize> = (0..n).collect();
    loop {
        let first: Vec<f64> = pick.iter().map(|i| all[*i]).collect();
        let second: Vec<f64> = (0..n + m).filter(|i| !pick.contains(i)).map(|i| all[i]).collect();
        total += 1;
        extreme += u64::from((wins(&first, &second) - middle).abs() >= distance - 1e-9);
        let Some(i) = (0..n).rev().find(|i| pick[*i] < m + i) else { break };
        pick[i] += 1;
        for k in i + 1..n {
            pick[k] = pick[k - 1] + 1;
        }
    }
    extreme as f64 / total as f64
}

/// From this probability on, a difference is not called one.
pub const CLEAR: f64 = 0.02;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn middle_and_range() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(range(&[4.0, 1.0, 2.0]), (1.0, 4.0));
    }

    #[test]
    fn known_probabilities() {
        // Complete separation of 5 and 5: 2 of 252 possible orders.
        let (a, b) = ([1.0, 2.0, 3.0, 4.0, 5.0], [6.0, 7.0, 8.0, 9.0, 10.0]);
        assert!((chance(&a, &b) - 2.0 / 252.0).abs() < 1e-12);
        assert!((chance(&b, &a) - 2.0 / 252.0).abs() < 1e-12);
        assert_eq!(chance(&a, &a), 1.0);
        // One disturbed measurement does not make a difference.
        assert!(chance(&[1.0, 2.0, 3.0, 4.0, 500.0], &[1.1, 2.1, 3.1, 4.1, 5.1]) > 0.5);
        // Three measurements each are never enough.
        assert!(chance(&a[..3], &b[..3]) > CLEAR);
    }
}
