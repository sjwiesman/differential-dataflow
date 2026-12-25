//! Example scalar functions for DDIR programs.

use std::collections::HashSet;

use regex::Regex;

ddir_udf::export! {
    /// Integer arithmetic the compiler can vectorize.
    pub fn mix(a: i64, b: i64) -> i64 { (a.wrapping_mul(3) ^ b).wrapping_add(a >> 7) }

    /// Distance in kilometres between two points given in degrees.
    pub fn haversine(a: (f64, f64), b: (f64, f64)) -> f64 {
        let half = |x: f64, y: f64| ((y - x).to_radians() / 2.0).sin().powi(2);
        let h = half(a.0, b.0) + a.0.to_radians().cos() * b.0.to_radians().cos() * half(a.1, b.1);
        2.0 * 6371.0 * h.sqrt().asin()
    }

    /// How alike two names are, from 0 to 1.
    pub fn jaro_winkler(a: &str, b: &str) -> f64 { strsim::jaro_winkler(a, b) }

    /// Whether `pattern` matches anywhere in the text.
    pub fn regex_match(pattern: &str) -> impl Fn(&str) -> bool {
        let regex = Regex::new(pattern).unwrap();
        move |text| regex.is_match(text)
    }

    /// Whether an id is in a list.
    pub fn one_of(ids: &[i64]) -> impl Fn(i64) -> bool {
        let ids: HashSet<i64> = ids.iter().copied().collect();
        move |id| ids.contains(&id)
    }

    /// The words of a text, in lower case.
    pub fn words(text: &str) -> Vec<String> { text.split_whitespace().map(str::to_lowercase).collect() }

    /// The largest reading at least `floor`, or why there is none.
    pub fn peak(readings: &[f64], floor: Option<f64>) -> Result<f64, String> {
        let most = readings.iter().copied().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))));
        match most {
            None => Err("no readings".into()),
            Some(m) if floor.is_some_and(|f| m < f) => Err(format!("peak {m} is low")),
            Some(m) => Ok(m),
        }
    }

    /// Panics when `b` is zero, and never ends when it is negative.
    #[allow(clippy::while_immutable_condition)]
    pub fn careless(a: i64, b: i64) -> i64 {
        let mut n = 0u64;
        while b < 0 { n = std::hint::black_box(n + 1); }
        a / b
    }
}
