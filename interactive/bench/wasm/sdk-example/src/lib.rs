//! Example plugin. Only the explicit SIMD example shares code with the control.
#[allow(dead_code)]
#[path = "../../guest/src/kernels.rs"]
mod kernels;

#[ddir_udf::module]
mod tools {
    use ddir_udf::{ByteLists, Bytes, Lists, NestedLists};
    use regex::bytes::{Regex, RegexBuilder};

    #[scalar]
    fn score(a: f64, b: f64) -> f64 {
        0.7 * a + 0.3 * b
    }

    #[vector]
    fn score_into(a: &[f64], b: &[f64], out: &mut [f64]) {
        for ((x, y), dst) in a.iter().zip(b).zip(out) {
            *dst = score(*x, *y);
        }
    }

    #[vector(in_place)]
    fn score_batch(a: &mut [f64], b: &[f64]) {
        for (x, y) in a.iter_mut().zip(b) {
            *x = score(*x, *y);
        }
    }

    #[scalar]
    fn iterate(mut x: f64) -> f64 {
        for _ in 0..64 {
            x = 3.9 * x * (1. - x)
        }
        x
    }

    #[vector]
    fn iterate_simd(xs: &[f64], out: &mut [f64]) {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        super::kernels::iterate_simd(xs, out);
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        super::kernels::iterate(xs, out);
    }

    #[scalar]
    fn dot(a: &[f64], b: &[f64]) -> f64 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[vector]
    fn dot_batch(a: Lists<'_, f64>, b: Lists<'_, f64>, out: &mut [f64]) {
        for ((x, y), dst) in a.iter().zip(b.iter()).zip(out) {
            *dst = dot(x, y);
        }
    }

    fn compile(pattern: &str) -> Result<Regex, regex::Error> {
        RegexBuilder::new(pattern).size_limit(2 << 20).build()
    }

    #[scalar(prepare = compile)]
    fn matches(re: &Regex, text: Bytes<'_>) -> bool {
        text.as_slice().is_some_and(|s| re.is_match(s))
    }

    #[vector(prepare = compile)]
    fn matches_batch(re: &Regex, text: ByteLists<'_>, out: &mut [u8]) {
        for (line, dst) in text.iter().zip(out) {
            *dst = matches(re, line) as u8;
        }
    }

    #[scalar]
    fn bounds(xs: &[i64]) -> Option<(i64, i64)> {
        let first = *xs.first()?;
        Some(
            xs.iter()
                .fold((first, first), |(lo, hi), &x| (lo.min(x), hi.max(x))),
        )
    }

    #[vector]
    fn tokenize(rows: Lists<'_, i64>, out: &mut NestedLists<i64>) {
        for row in rows.iter() {
            for word in row.split(|&x| x == 32) {
                out.push_list(word)
            }
            out.finish_row()
        }
    }

    #[scalar]
    fn unwrap_zero(x: Option<i64>) -> i64 {
        x.unwrap_or_default()
    }

    #[scalar]
    fn version() -> i64 {
        1
    }

    #[scalar]
    fn transfer(a: f64, _: f64) -> f64 {
        a
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ordinary_rust_calls() {
            let mut x = [2., 4., 6.];
            let y = [12., 2., 1.];
            let expected = std::array::from_fn(|i| score(x[i], y[i]));
            score_batch(&mut x, &y);
            assert_eq!(x, expected);
            assert_eq!(bounds(&[]), None);
            assert_eq!(bounds(&[3, 6, -11]), Some((-11, 6)));
        }

        #[test]
        fn prepared_scalar_and_batch_agree() {
            let re = compile("^cat$").unwrap();
            let lines = ByteLists::from(Lists {
                ends: &[0, 3, 6, 9],
                values: b"catdogcat",
            });
            let mut output = [9; 4];
            matches_batch(&re, lines, &mut output);
            assert_eq!(output, [0, 1, 0, 1]);
            for (line, flag) in lines.iter().zip(output) {
                assert_eq!(matches(&re, line), flag == 1)
            }
        }

        #[test]
        fn lists_keep_empty_fields_and_wide_integers() {
            let rows = Lists {
                ends: &[0, 3],
                values: &[32, 355, 32],
            };
            let mut out = NestedLists::default();
            tokenize(rows, &mut out);
            let (outer, inner, values) = out.columns();
            assert_eq!(outer, [1, 4]);
            assert_eq!(inner, [0, 0, 1, 1]);
            assert_eq!(values, [355]);
        }
    }
}
