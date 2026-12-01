//! Time windows of `journal check --since` and of the API (`?since=`).

/// Start of a window such as `30m`, `24h`, `7d`, in ms since the epoch;
/// `None` for `all`. Shared by `journal check --since` and the API.
pub fn window_start(text: &str, now_ms: i64) -> Result<Option<i64>, String> {
    if text == "all" {
        return Ok(None);
    }
    let (number, unit) = text.split_at(text.len().saturating_sub(1));
    let seconds = match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => 0,
    };
    match number.parse::<i64>() {
        Ok(n) if seconds > 0 && (0..=36_500 * 86_400).contains(&(n * seconds)) => {
            Ok(Some(now_ms - n * seconds * 1000))
        }
        _ => Err(format!("30m, 24h, 7d ou all, pas {text}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_parsed_and_bounded() {
        let now = 10_000_000_000;
        assert_eq!(window_start("all", now), Ok(None));
        assert_eq!(window_start("30m", now), Ok(Some(now - 1_800_000)));
        assert_eq!(window_start("7d", now), Ok(Some(now - 604_800_000)));
        for bad in ["", "h", "24", "-1h", "1y", "99999999999d"] {
            assert!(window_start(bad, now).is_err(), "{bad:?}");
        }
    }
}
