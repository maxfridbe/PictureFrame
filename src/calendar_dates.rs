//! Pure date-arithmetic helpers and swipe-decision logic for the fullscreen
//! calendar views (Day / Week / Month / Year). No egui, no chrono beyond
//! `NaiveDate`; every function here is deterministic and unit-tested.

use chrono::{Datelike, NaiveDate};

/// The four fullscreen calendar views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalView {
    Day,
    #[default]
    Week,
    Month,
    Year,
}

impl CalView {
    /// Short header label.
    pub fn label(self) -> &'static str {
        match self {
            CalView::Day => "Day",
            CalView::Week => "Week",
            CalView::Month => "Month",
            CalView::Year => "Year",
        }
    }

    /// The four views in display order.
    pub const ALL: [CalView; 4] = [CalView::Day, CalView::Week, CalView::Month, CalView::Year];
}

/// Number of days in the given month of `year` (leap-year aware).
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// First day (1-based) of the week-grid column for `date` when weeks start on
/// Monday: `0` = Monday .. `6` = Sunday.
pub fn weekday_mon0(date: NaiveDate) -> u32 {
    // chrono's Monday=1 .. Sunday=7 -> shift to Monday=0.
    date.weekday().num_days_from_monday()
}

/// Shifts a date by `n` months (may be negative), clamping the day to the
/// target month's length (e.g. Jan 31 + 1 month = Feb 28/29). The month
/// sequence is continuous across year boundaries.
pub fn shift_months(date: NaiveDate, n: i32) -> NaiveDate {
    let total = (date.year() as i64 * 12 + (date.month0() as i64)) + n as i64;
    let year = (total.div_euclid(12)) as i32;
    let month = (total.rem_euclid(12)) as u32 + 1;
    let day = date.day().min(days_in_month(year, month));
    NaiveDate::from_ymd_opt(year, month, day)
        .unwrap_or_else(|| NaiveDate::from_ymd_opt(year, month, 1).expect("valid y/m"))
}

/// Shifts a date by `n` years (may be negative), clamping Feb 29 -> Feb 28.
pub fn shift_years(date: NaiveDate, n: i32) -> NaiveDate {
    shift_months(date, n * 12)
}

/// First day of the month containing `date`.
pub fn month_start(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).expect("valid y/m")
}

/// The Monday-based start of the week containing `date`.
#[allow(dead_code)] // used by unit tests; kept as a documented helper
pub fn week_start_mon(date: NaiveDate) -> NaiveDate {
    date - chrono::Duration::days(weekday_mon0(date) as i64)
}

/// The week offset (in weeks relative to `today`) such that the week starting
/// at `today + offset * 7` days contains `date`. Used when switching into the
/// Week view so it honours the date currently being looked at instead of
/// snapping back to the current week.
pub fn week_offset_for(today: NaiveDate, date: NaiveDate) -> i64 {
    (date - today).num_days().div_euclid(7)
}

/// Swipe decision for a horizontal drag delta.
///
/// - `dx > threshold` (finger moved right) -> [`Swipe::Prev`]
/// - `dx < -threshold` (finger moved left) -> [`Swipe::Next`]
/// - otherwise -> [`Swipe::None`] (spring back).
///
/// A drag that is mostly vertical (`|dy| > 2 * |dx|`) never navigates, so
/// vertical scrolling inside lists keeps working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swipe {
    Prev,
    Next,
    None,
}

/// Horizontal distance in pixels a drag must travel before it commits.
pub const SWIPE_THRESHOLD_PX: f32 = 80.0;

/// Decides the swipe outcome from a drag delta `(dx, dy)`.
pub fn swipe_decision(dx: f32, dy: f32) -> Swipe {
    if dy.abs() > 2.0 * dx.abs() {
        return Swipe::None;
    }
    if dx > SWIPE_THRESHOLD_PX {
        Swipe::Prev
    } else if dx < -SWIPE_THRESHOLD_PX {
        Swipe::Next
    } else {
        Swipe::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn month_lengths() {
        assert_eq!(days_in_month(2025, 1), 31);
        assert_eq!(days_in_month(2025, 2), 28);
        assert_eq!(days_in_month(2025, 4), 30);
        assert_eq!(days_in_month(2025, 12), 31);
        assert_eq!(days_in_month(2025, 13), 0);
    }

    #[test]
    fn leap_years() {
        assert_eq!(days_in_month(2024, 2), 29); // divisible by 4
        assert_eq!(days_in_month(1900, 2), 28); // divisible by 100, not 400
        assert_eq!(days_in_month(2000, 2), 29); // divisible by 400
        assert_eq!(days_in_month(2100, 2), 28);
    }

    #[test]
    fn shift_months_clamps_day() {
        // Jan 31 + 1 month -> Feb 28 (non-leap) / Feb 29 (leap).
        assert_eq!(shift_months(date(2025, 1, 31), 1), date(2025, 2, 28));
        assert_eq!(shift_months(date(2024, 1, 31), 1), date(2024, 2, 29));
        // Mar 31 - 1 month -> Feb 28/29; backward into previous year.
        assert_eq!(shift_months(date(2025, 3, 31), -1), date(2025, 2, 28));
    }

    #[test]
    fn shift_months_crosses_year_boundaries() {
        assert_eq!(shift_months(date(2025, 12, 15), 1), date(2026, 1, 15));
        assert_eq!(shift_months(date(2026, 1, 15), -1), date(2025, 12, 15));
        assert_eq!(shift_months(date(2025, 12, 31), 12), date(2026, 12, 31));
        assert_eq!(shift_months(date(2025, 1, 1), -1), date(2024, 12, 1));
    }

    #[test]
    fn shift_years_leap_clamp() {
        assert_eq!(shift_years(date(2024, 2, 29), 1), date(2025, 2, 28));
        assert_eq!(shift_years(date(2024, 2, 29), 4), date(2028, 2, 29));
        assert_eq!(shift_years(date(2025, 6, 15), -2), date(2023, 6, 15));
    }

    #[test]
    fn month_start_and_week_start() {
        assert_eq!(month_start(date(2025, 7, 9)), date(2025, 7, 1));
        // 2025-07-09 is a Wednesday -> Monday is 2025-07-07.
        assert_eq!(week_start_mon(date(2025, 7, 9)), date(2025, 7, 7));
        // Sunday 2025-07-13 -> Monday 2025-07-07.
        assert_eq!(week_start_mon(date(2025, 7, 13)), date(2025, 7, 7));
        // Monday itself is unchanged.
        assert_eq!(week_start_mon(date(2025, 7, 7)), date(2025, 7, 7));
    }

    #[test]
    fn weekday_mon0_mapping() {
        // 2025-07-07 Monday -> 0, 2025-07-13 Sunday -> 6.
        assert_eq!(weekday_mon0(date(2025, 7, 7)), 0);
        assert_eq!(weekday_mon0(date(2025, 7, 13)), 6);
    }

    #[test]
    fn week_offset_for_maps_date_to_containing_week() {
        // The week grid is anchored to today's weekday (week = [today+7o, today+7o+6]),
        // so week_offset_for must return the offset whose week contains `date`.
        let today = date(2026, 12, 12);
        // The reviewer's scenario: focus March 1 2027 while looking at Year
        // view; switching to Week must land on the week containing it, not
        // the current week.
        let target = date(2027, 3, 1);
        let off = week_offset_for(today, target);
        let anchor = today + chrono::Duration::days(off * 7);
        assert!(anchor <= target && target < anchor + chrono::Duration::days(7));
        // Today itself -> offset 0.
        assert_eq!(week_offset_for(today, today), 0);
        // A few days ahead of today stays in the current week.
        assert_eq!(week_offset_for(today, today + chrono::Duration::days(3)), 0);
        // A few days behind today belongs to the previous week grid.
        let off_back = week_offset_for(today, today - chrono::Duration::days(3));
        let anchor_back = today + chrono::Duration::days(off_back * 7);
        assert!(anchor_back <= today - chrono::Duration::days(3)
            && today - chrono::Duration::days(3) < anchor_back + chrono::Duration::days(7));
        // Exactly one week ahead -> +1; two weeks behind -> -2.
        assert_eq!(week_offset_for(today, today + chrono::Duration::days(7)), 1);
        assert_eq!(week_offset_for(today, today - chrono::Duration::days(14)), -2);
    }

    #[test]
    fn swipe_threshold() {
        // Finger moved right (dx > 0) = previous period.
        assert_eq!(swipe_decision(120.0, 0.0), Swipe::Prev);
        // Finger moved left (dx < 0) = next period.
        assert_eq!(swipe_decision(-120.0, 0.0), Swipe::Next);
        assert_eq!(swipe_decision(79.0, 0.0), Swipe::None); // under threshold
        assert_eq!(swipe_decision(-79.0, 0.0), Swipe::None);
        assert_eq!(swipe_decision(80.0, 0.0), Swipe::None); // exactly at threshold: not > threshold
        assert_eq!(swipe_decision(-80.0, 0.0), Swipe::None);
    }

    #[test]
    fn swipe_vertical_is_not_navigational() {
        // Mostly vertical drag: never navigates even if dx exceeds threshold.
        assert_eq!(swipe_decision(0.0, 200.0), Swipe::None);
        assert_eq!(swipe_decision(90.0, 200.0), Swipe::None);
        assert_eq!(swipe_decision(-90.0, -200.0), Swipe::None);
        // Slightly diagonal still navigates.
        assert_eq!(swipe_decision(100.0, 30.0), Swipe::Prev);
    }

    #[test]
    fn view_labels() {
        assert_eq!(CalView::Day.label(), "Day");
        assert_eq!(CalView::Week.label(), "Week");
        assert_eq!(CalView::Month.label(), "Month");
        assert_eq!(CalView::Year.label(), "Year");
        assert_eq!(CalView::default(), CalView::Week);
    }
}