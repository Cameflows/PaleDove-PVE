use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Timelike, Utc};

pub fn cycle_months(cycle: &str) -> i32 {
    match cycle {
        "MONTHLY" => 1,
        "QUARTERLY" => 3,
        "SEMIANNUAL" => 6,
        "ANNUAL" => 12,
        _ => 1,
    }
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .unwrap()
        .pred_opt()
        .unwrap()
        .day()
}

/// 按自然月叠加，保持“日”锚点（如 1 月 31 日 + 1 月 = 2 月 28/29 日）
pub fn add_months(date: DateTime<Utc>, months: i32, anchor_day: Option<u32>) -> DateTime<Utc> {
    let anchor = anchor_day.unwrap_or_else(|| date.day());
    let total_months = date.year() * 12 + (date.month() as i32 - 1) + months;
    let target_year = total_months.div_euclid(12);
    let target_month = (total_months.rem_euclid(12) + 1) as u32;
    let max_day = days_in_month(target_year, target_month);
    let day = anchor.min(max_day).max(1);
    Utc.with_ymd_and_hms(
        target_year,
        target_month,
        day,
        date.hour(),
        date.minute(),
        date.second(),
    )
    .single()
    .unwrap_or(date)
}

pub fn add_cycle(date: DateTime<Utc>, cycle: &str, anchor_day: Option<u32>) -> DateTime<Utc> {
    add_months(date, cycle_months(cycle), anchor_day)
}

fn months_between(from: DateTime<Utc>, to: DateTime<Utc>) -> i32 {
    (to.year() - from.year()) * 12 + (to.month() as i32 - from.month() as i32)
}

pub fn next_traffic_reset(from: DateTime<Utc>, opened_at: DateTime<Utc>) -> DateTime<Utc> {
    let mut k = months_between(opened_at, from).max(0);
    let mut candidate = add_months(opened_at, k, None);
    while candidate <= from {
        k += 1;
        candidate = add_months(opened_at, k, None);
    }
    candidate
}

pub fn traffic_cycle_start(reset_at: DateTime<Utc>, opened_at: DateTime<Utc>) -> DateTime<Utc> {
    let k = months_between(opened_at, reset_at);
    if k <= 1 {
        opened_at
    } else {
        add_months(opened_at, k - 1, None)
    }
}

pub fn start_of_day_utc(date: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(date.year(), date.month(), date.day(), 0, 0, 0)
        .single()
        .unwrap()
}

pub fn node_traffic_period(reset_day: i32, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let day = reset_day.clamp(1, 28) as u32;
    let mut start = Utc
        .with_ymd_and_hms(now.year(), now.month(), day, 0, 0, 0)
        .single()
        .unwrap();
    if start > now {
        start = add_months(start, -1, Some(day));
    }
    let end = add_months(start, 1, Some(day));
    (start, end)
}
