//! Compares a GitHub release tag (v1.2.3) with this build's version: the first three numbers only (C# `ReleaseVersion`).

pub fn is_newer(latest_tag: &str, current: &str) -> bool {
    let (Some(a), Some(b)) = (parts(latest_tag), parts(current)) else { return false };
    for i in 0..3 {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    false
}

/// "v1.2.3.4+build" -> [1,2,3]; missing numbers are 0; None when it does not start with a number.
fn parts(version: &str) -> Option<[i32; 3]> {
    let core: Vec<&str> = version.trim_start_matches(['v', 'V']).split('+').next()?.split('.').collect();
    core[0].trim().parse::<i32>().ok()?;
    let mut p = [0; 3];
    for (i, s) in core.iter().take(3).enumerate() {
        p[i] = s.trim().parse().unwrap_or(0);
    }
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_first_three_numbers() {
        for (latest, current, expected) in [
            ("v1.0.2", "1.0.1.0", true),
            ("v1.0.1", "1.0.1.0", false),
            ("v1.0.0", "1.0.1", false),
            ("v1.10.0", "1.9.9", true),
            ("v0.3.1", "0.3.1+20261114.1200", false),
            ("nightly", "1.0.0", false),
        ] {
            assert_eq!(is_newer(latest, current), expected, "{latest} vs {current}");
        }
    }
}
