use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::shared::money_str;
use crate::time::{add_months, days_in_month};

pub struct BillingPeriods {
    pub as_of: DateTime<Utc>,
    pub today_start: DateTime<Utc>,
    pub month_start: DateTime<Utc>,
    pub last_month_start: DateTime<Utc>,
    pub last_month_end: DateTime<Utc>,
}

pub fn billing_periods(date: DateTime<Utc>) -> BillingPeriods {
    let today_start = Utc
        .with_ymd_and_hms(date.year(), date.month(), date.day(), 0, 0, 0)
        .single()
        .unwrap_or(date);
    let month_start = Utc
        .with_ymd_and_hms(date.year(), date.month(), 1, 0, 0, 0)
        .single()
        .unwrap_or(date);
    let last_month_start = add_months(month_start, -1, Some(1));
    let lm_days = days_in_month(last_month_start.year(), last_month_start.month());
    let last_month_end = if date.day() > lm_days {
        month_start
    } else {
        Utc.with_ymd_and_hms(
            last_month_start.year(),
            last_month_start.month(),
            date.day(),
            date.hour(),
            date.minute(),
            date.second(),
        )
        .single()
        .unwrap_or(month_start)
    };
    BillingPeriods {
        as_of: date,
        today_start,
        month_start,
        last_month_start,
        last_month_end,
    }
}

pub fn billing_change(current: Decimal, previous: Decimal) -> Value {
    let diff = current - previous;
    let percent = if previous > Decimal::ZERO {
        let p = (diff * Decimal::from(100) / previous).round_dp(1);
        p.to_string().parse::<f64>().ok()
    } else {
        None
    };
    json!({
        "difference": money_str(diff),
        "percent": percent,
    })
}
