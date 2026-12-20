use chrono::NaiveDate;

// Fill missing components for calendar validation only. A yearless leap day is valid.
fn calendar(s: &str) -> bool {
    let full = match s.len() {
        4 => format!("{s}-01-01"),
        7 if s.starts_with("--") => format!("2000-{}", &s[2..]),
        7 => format!("{s}-01"),
        10 => s.to_owned(),
        _ => return false,
    };
    full.bytes().enumerate().all(|(i, b)| match i {
        4 | 7 => b == b'-',
        _ => b.is_ascii_digit(),
    }) && NaiveDate::parse_from_str(&full, "%Y-%m-%d").is_ok()
}

fn unit(s: &str, limit: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()) && s < limit
}

fn hour_minute(s: &str) -> bool {
    s.split_once(':')
        .is_some_and(|(h, m)| unit(h, "24") && unit(m, "60"))
}

/// Check the supplied precision without inventing a date or converting time zones.
pub fn date_time(s: &str) -> bool {
    let clock = match s.split_once('T') {
        Some((date, clock)) => {
            if date.len() != 10 || !calendar(date) {
                return false;
            }
            clock
        }
        None if !s.contains(':') => return calendar(s),
        None => s,
    };
    let time = match clock.split_once(['+', '-']) {
        Some((time, offset)) if hour_minute(offset) => time,
        Some(_) => return false,
        None => clock.strip_suffix('Z').unwrap_or(clock),
    };
    if hour_minute(time) {
        return true;
    }
    let Some((hm, seconds)) = time.rsplit_once(':') else {
        return false;
    };
    let sec = match seconds.split_once('.') {
        Some((sec, frac)) if !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()) => sec,
        Some(_) => return false,
        None => seconds,
    };
    hour_minute(hm) && unit(sec, "60")
}
