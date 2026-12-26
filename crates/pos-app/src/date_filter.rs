//! The date button on Sales > Transactions (Python: ui/shared/date_filter.py): quick ranges, and a
//! calendar where one click picks a day and a second, later one makes it a range.

use chrono::{Datelike, Days, Months, NaiveDate};

pub const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

#[derive(Default)]
pub struct DateFilter {
    /// First and last day, both included; `None` is every date.
    range: Option<(NaiveDate, NaiveDate)>,
    /// One day has been clicked: a later click ends the range.
    picking: bool,
    /// The first of the month the calendar shows.
    month: NaiveDate,
}

impl DateFilter {
    /// Opens on the month of the chosen range's end, else this month.
    pub fn open(&mut self, today: NaiveDate) {
        self.picking = false;
        let shown = self.range.map_or(today, |r| r.1);
        self.month = shown.with_day(1).unwrap_or(shown);
    }

    /// Moves the calendar `by` months.
    pub fn step(&mut self, by: i32) {
        let n = Months::new(by.unsigned_abs());
        let next = if by < 0 { self.month.checked_sub_months(n) } else { self.month.checked_add_months(n) };
        self.month = next.unwrap_or(self.month);
    }

    /// A quick range: "today", "yesterday", "week", "month" or "all".
    pub fn choose(&mut self, key: &str, today: NaiveDate) {
        let back = |n| today.checked_sub_days(Days::new(n)).unwrap_or(today);
        self.picking = false;
        self.range = match key {
            "today" => Some((today, today)),
            "yesterday" => Some((back(1), back(1))),
            "week" => Some((back(6), today)),
            "month" => Some((today.with_day(1).unwrap_or(today), today)),
            _ => None,
        };
    }

    /// A click on a day. True when it completed a range.
    pub fn pick(&mut self, day: NaiveDate) -> bool {
        match self.range {
            Some((start, _)) if self.picking && day > start => {
                self.range = Some((start, day));
                self.picking = false;
                true
            }
            _ => {
                self.range = Some((day, day));
                self.picking = true;
                false
            }
        }
    }

    /// The six weeks on show, Sunday first.
    pub fn grid(&self) -> Vec<NaiveDate> {
        let lead = u64::from(self.month.weekday().num_days_from_sunday());
        let first = self.month.checked_sub_days(Days::new(lead)).unwrap_or(self.month);
        first.iter_days().take(42).collect()
    }

    pub fn month(&self) -> NaiveDate {
        self.month
    }

    pub fn range(&self) -> Option<(NaiveDate, NaiveDate)> {
        self.range
    }

    /// The range as the database wants it; both empty for every date.
    pub fn bounds(&self) -> (String, String) {
        self.range.map_or_else(Default::default, |(a, z)| (a.to_string(), z.to_string()))
    }

    /// What the button says.
    pub fn label(&self, today: NaiveDate) -> String {
        let short = |d: NaiveDate| {
            let year = if d.year() == today.year() { String::new() } else { format!(" {}", d.year()) };
            format!("{} {}{year}", d.day(), MONTHS[d.month0() as usize].get(..3).unwrap_or(""))
        };
        match self.range {
            None => "All dates".into(),
            Some((a, z)) if a == z => short(a),
            Some((a, z)) => format!("{} – {}", short(a), short(z)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn the_quick_ranges_count_back_from_today() {
        let today = day(2026, 12, 3);
        let mut f = DateFilter::default();
        for (key, from, to) in [("today", today, today), ("yesterday", day(2026, 12, 2), day(2026, 12, 2)), ("week", day(2026, 11, 27), today), ("month", day(2026, 12, 1), today)] {
            f.choose(key, today);
            assert_eq!(f.range(), Some((from, to)), "{key}");
        }
        f.choose("all", today);
        assert_eq!((f.range(), f.bounds()), (None, (String::new(), String::new())));
    }

    #[test]
    fn a_second_later_day_makes_a_range_and_anything_else_starts_again() {
        let mut f = DateFilter::default();
        f.open(day(2026, 12, 26));
        assert!(!f.pick(day(2026, 12, 22)));
        assert_eq!(f.bounds(), ("2026-12-22".into(), "2026-12-22".into()));
        assert!(f.pick(day(2026, 12, 26)));
        assert_eq!(f.bounds(), ("2026-12-22".into(), "2026-12-26".into()));
        assert!(!f.pick(day(2026, 12, 24)));
        assert!(!f.pick(day(2026, 12, 10))); // earlier: a new first day
        assert_eq!(f.range(), Some((day(2026, 12, 10), day(2026, 12, 10))));
        f.open(day(2026, 12, 26)); // reopening forgets the half-made range
        assert!(!f.pick(day(2026, 12, 12)));
        assert_eq!(f.range(), Some((day(2026, 12, 12), day(2026, 12, 12))));
    }

    #[test]
    fn the_button_names_the_days_with_the_year_only_when_it_is_not_this_one() {
        let today = day(2026, 12, 26);
        let mut f = DateFilter::default();
        assert_eq!(f.label(today), "All dates");
        f.pick(day(2025, 12, 30));
        assert_eq!(f.label(today), "30 Dec 2025");
        f.pick(day(2026, 1, 2));
        assert_eq!(f.label(today), "30 Dec 2025 – 2 Jan");
    }

    #[test]
    fn the_calendar_shows_six_weeks_from_a_sunday_and_steps_over_the_year() {
        let mut f = DateFilter::default();
        f.open(day(2026, 12, 26));
        let grid = f.grid();
        assert_eq!((grid.len(), grid[0], grid[41]), (42, day(2026, 11, 29), day(2027, 1, 9)));
        f.step(1);
        assert_eq!(f.month(), day(2027, 1, 1));
        f.step(-2);
        assert_eq!(f.month(), day(2026, 11, 1));
    }
}
