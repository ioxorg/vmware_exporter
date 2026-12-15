//! Prometheus text exposition format (version 0.0.4) for domain metric families.

use std::fmt::Write;

use vmware_exporter_domain::metric::{MetricFamily, MetricKind};

fn escape_help(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
}

fn escape_label_value(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
}

fn write_value(value: f64, out: &mut String) {
    if value.is_nan() {
        out.push_str("NaN");
    } else if value.is_infinite() {
        out.push_str(if value > 0.0 { "+Inf" } else { "-Inf" });
    } else {
        let _ = write!(out, "{value}");
    }
}

/// Renders families in order; families without samples are skipped.
pub fn encode(families: &[MetricFamily]) -> String {
    let mut out = String::new();
    for family in families.iter().filter(|f| !f.samples.is_empty()) {
        let kind = match family.kind {
            MetricKind::Gauge => "gauge",
        };
        out.push_str("# HELP ");
        out.push_str(&family.name);
        out.push(' ');
        escape_help(&family.help, &mut out);
        out.push_str("\n# TYPE ");
        out.push_str(&family.name);
        out.push(' ');
        out.push_str(kind);
        out.push('\n');
        for sample in &family.samples {
            out.push_str(&family.name);
            if !family.label_names.is_empty() {
                out.push('{');
                for (i, (name, value)) in family.label_names.iter().zip(&sample.labels).enumerate()
                {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(name);
                    out.push_str("=\"");
                    escape_label_value(value, &mut out);
                    out.push('"');
                }
                out.push('}');
            }
            out.push(' ');
            write_value(sample.value, &mut out);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn family(labels: &[&str], rows: &[(&[&str], f64)]) -> MetricFamily {
        let mut f = MetricFamily::gauge(
            "m",
            "help",
            labels.iter().map(|s| (*s).to_owned()).collect(),
        );
        for (values, v) in rows {
            f.push(values.iter().map(|s| (*s).to_owned()).collect(), *v)
                .unwrap();
        }
        f
    }

    #[test]
    fn renders_help_type_and_samples() {
        let out = encode(&[family(
            &["a", "b"],
            &[(&["x", "y"], 1.0), (&["", "z"], 0.25)],
        )]);
        assert_eq!(
            out,
            "# HELP m help\n# TYPE m gauge\nm{a=\"x\",b=\"y\"} 1\nm{a=\"\",b=\"z\"} 0.25\n"
        );
    }

    #[test]
    fn omits_braces_without_labels_and_skips_empty_families() {
        let out = encode(&[family(&[], &[(&[], 3.0)]), family(&["a"], &[])]);
        assert_eq!(out, "# HELP m help\n# TYPE m gauge\nm 3\n");
        assert_eq!(encode(&[]), "");
    }

    #[test]
    fn escapes_help_and_label_values() {
        let mut f = family(&["a"], &[(&["q\"\\\n"], 1.0)]);
        f.help = "line1\nback\\slash".to_owned();
        let out = encode(&[f]);
        assert!(out.contains("# HELP m line1\\nback\\\\slash\n"));
        assert!(out.contains("m{a=\"q\\\"\\\\\\n\"} 1\n"));
    }

    #[test]
    fn formats_special_floats() {
        let out = encode(&[family(
            &[],
            &[
                (&[], f64::NAN),
                (&[], f64::INFINITY),
                (&[], f64::NEG_INFINITY),
                (&[], -0.5),
                (&[], 1.5e9),
            ],
        )]);
        let values: Vec<_> = out.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            values,
            ["m NaN", "m +Inf", "m -Inf", "m -0.5", "m 1500000000"]
        );
    }

    proptest! {
        #[test]
        fn every_sample_is_one_line_whatever_the_label_value(v in ".*") {
            let out = encode(&[family(&["a"], &[(&[v.as_str()], 1.0)])]);
            prop_assert_eq!(out.lines().count(), 3);
        }
    }
}
