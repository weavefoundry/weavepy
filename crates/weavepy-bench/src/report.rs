//! JSON / markdown report formatting and ratio-based gating for the
//! bench runner (RFC 0058 WS1).

use serde::{Deserialize, Serialize};

use crate::stats;

/// One sample summary — captures the timing distribution for a
/// single (fixture × runtime) pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSet {
    pub samples: Vec<f64>,
    pub mean_ns: f64,
    pub median_ns: f64,
    pub p95_ns: f64,
    pub stddev_ns: f64,
    /// Peak resident set size across the samples' subprocesses, in
    /// bytes (RFC 0059 WS5b). `None` in pre-v3 baselines and on
    /// platforms without an rusage source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rss_bytes: Option<u64>,
}

impl RunSet {
    /// Build a [`RunSet`] from raw timing samples (in nanoseconds).
    pub fn from_samples_ns(samples: &[f64]) -> Self {
        Self {
            samples: samples.to_vec(),
            mean_ns: stats::mean(samples),
            median_ns: stats::median(samples),
            p95_ns: stats::percentile(samples, 95.0),
            stddev_ns: stats::stddev(samples),
            max_rss_bytes: None,
        }
    }

    /// Attach the peak RSS observed across the samples (RFC 0059 WS5b).
    #[must_use]
    pub fn with_max_rss(mut self, max_rss_bytes: Option<u64>) -> Self {
        self.max_rss_bytes = max_rss_bytes;
        self
    }
}

/// One row of the bench report — fixture name, work parameter,
/// timing for each runtime, and the WeavePy/CPython median ratio
/// (slowdown; lower is better, 1.0 = parity).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    pub name: String,
    pub work: u32,
    pub weavepy: RunSet,
    #[serde(default)]
    pub cpython: Option<RunSet>,
    /// The `WEAVEPY_JIT=0` column (RFC 0067 WS4, made default-on and
    /// gated by RFC 0077 WS1). The `weavepy` column measures the
    /// default binary — which ships with the tier-2 JIT — and this
    /// column measures the tier-1 floor every non-compiled frame,
    /// deopt, and generic call runs on. (Pre-v5 baselines carried a
    /// `jit` column instead; v5 re-recorded them, so old files simply
    /// lack this field; pre-v6 files carry it as `null`.)
    #[serde(default)]
    pub interp: Option<RunSet>,
    /// `interp.median_ns / cpython.median_ns` (RFC 0077 WS1). Gated
    /// like [`Self::ratio`] whenever both the new and the baseline
    /// row carry one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interp_ratio: Option<f64>,
    /// The merge-base binary's timings, when `gate --base-weavepy`
    /// ran an A/B comparison (never persisted into baselines — the
    /// base binary is meaningful only within the run that measured
    /// it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<RunSet>,
    /// `weavepy.median_ns / base.median_ns` — the A/B gate's subject.
    /// Both legs run interleaved on the same machine in the same
    /// process tree, so machine skew cancels exactly; 1.0 = parity
    /// with the merge-base binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ratio: Option<f64>,
    /// `weavepy.median_ns / cpython.median_ns`.
    #[serde(default)]
    pub ratio: Option<f64>,
    /// `weavepy.max_rss_bytes / cpython.max_rss_bytes` (RFC 0059
    /// WS5b). Reported, not gated this wave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_ratio: Option<f64>,
}

impl Row {
    pub fn new(
        name: String,
        work: u32,
        weavepy: RunSet,
        cpython: Option<RunSet>,
        interp: Option<RunSet>,
    ) -> Self {
        let ratio = cpython
            .as_ref()
            .filter(|c| c.median_ns > 0.0 && weavepy.median_ns > 0.0)
            .map(|c| weavepy.median_ns / c.median_ns);
        let interp_ratio = match (&interp, &cpython) {
            (Some(i), Some(c)) if i.median_ns > 0.0 && c.median_ns > 0.0 => {
                Some(i.median_ns / c.median_ns)
            }
            _ => None,
        };
        let memory_ratio = match (
            weavepy.max_rss_bytes,
            cpython.as_ref().and_then(|c| c.max_rss_bytes),
        ) {
            (Some(w), Some(c)) if w > 0 && c > 0 => Some(w as f64 / c as f64),
            _ => None,
        };
        Self {
            name,
            work,
            weavepy,
            cpython,
            interp,
            interp_ratio,
            base: None,
            base_ratio: None,
            ratio,
            memory_ratio,
        }
    }

    /// This A/B row and `other`, a second measurement of the same fixture:
    /// the faster run of each binary, compared with each other.
    pub fn best_of(self, other: Row) -> Self {
        let mut row = self;
        if other.weavepy.median_ns < row.weavepy.median_ns {
            row.weavepy = other.weavepy;
            row.ratio = other.ratio;
            row.memory_ratio = other.memory_ratio;
            row.cpython = other.cpython;
        }
        let base = match (row.base.take(), other.base) {
            (Some(a), Some(b)) if b.median_ns < a.median_ns => Some(b),
            (a, b) => a.or(b),
        };
        row.with_base(base)
    }

    /// Attach a merge-base leg (A/B gate mode) and compute
    /// [`Self::base_ratio`].
    #[must_use]
    pub fn with_base(mut self, base: Option<RunSet>) -> Self {
        self.base_ratio = base
            .as_ref()
            .filter(|b| b.median_ns > 0.0 && self.weavepy.median_ns > 0.0)
            .map(|b| self.weavepy.median_ns / b.median_ns);
        self.base = base;
        self
    }
}

/// Top-level report shape. Persisted per platform as
/// `baselines/bench-{os}-{arch}.json` (RFC 0062 WS3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub version: u32,
    pub host: String,
    pub created_at: String,
    /// Platform the report was measured on, as `{os}-{arch}` (RFC
    /// 0062 WS3). `gate` refuses to compare against a baseline whose
    /// recorded platform mismatches the host, so a copied
    /// per-platform file can't silently lie. `None` only in pre-v4
    /// baselines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Geometric mean of the per-fixture WeavePy/CPython ratios
    /// (fixtures without a CPython column, and the accelerator census
    /// rows in `fixtures::CENSUS_FIXTURES`, are excluded).
    #[serde(default)]
    pub geomean_ratio: Option<f64>,
    /// Geometric mean of the per-fixture interpreter-only/CPython
    /// ratios (RFC 0077 WS1; rows without an `interp` leg are
    /// excluded). Gated alongside [`Self::geomean_ratio`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interp_geomean_ratio: Option<f64>,
    pub rows: Vec<Row>,
}

impl Report {
    pub fn new(rows: Vec<Row>) -> Self {
        let in_geomean = |r: &&Row| !crate::fixtures::CENSUS_FIXTURES.contains(&r.name.as_str());
        let ratios: Vec<f64> = rows
            .iter()
            .filter(in_geomean)
            .filter_map(|r| r.ratio)
            .collect();
        let geomean_ratio = if ratios.is_empty() {
            None
        } else {
            Some(stats::geometric_mean(&ratios))
        };
        let interp_ratios: Vec<f64> = rows
            .iter()
            .filter(in_geomean)
            .filter_map(|r| r.interp_ratio)
            .collect();
        let interp_geomean_ratio = if interp_ratios.is_empty() {
            None
        } else {
            Some(stats::geometric_mean(&interp_ratios))
        };
        Self {
            // v3 (RFC 0059 WS5b): rows carry `max_rss_bytes` +
            // `memory_ratio`. v4 (RFC 0062 WS3): top level carries
            // `platform` and baselines are per-platform files.
            // v5 (RFC 0067 WS4): `weavepy` measures the default
            // binary (JIT on); the optional extra column is `interp`
            // (`WEAVEPY_JIT=0`), replacing v4's `jit` column.
            // v6 (RFC 0077 WS1): `interp` is default-on, rows carry
            // `interp_ratio`, and the top level carries
            // `interp_geomean_ratio`; both are gated.
            // Older files still deserialize (new fields are `Option`
            // with serde defaults) but `gate` refuses baselines
            // without a platform stamp — see [`Self::check_platform`].
            version: 6,
            host: hostname_or_unknown(),
            created_at: now_rfc3339(),
            platform: Some(crate::fixtures::platform_key()),
            geomean_ratio,
            interp_geomean_ratio,
            rows,
        }
    }

    /// Refuse to gate against a baseline recorded on a different
    /// platform (RFC 0062 WS3). Ratios are host-independent in
    /// degree but not in kind — a foreign baseline silently shifts
    /// the bar. A baseline without a recorded platform is refused
    /// too: per-platform files only exist post-v4, so a missing
    /// stamp means the file was copied or hand-edited.
    pub fn check_platform(&self, host_platform: &str) -> Result<(), String> {
        match &self.platform {
            Some(p) if p == host_platform => Ok(()),
            Some(p) => Err(format!(
                "baseline platform mismatch: baseline was measured on '{p}' but this host \
                 is '{host_platform}' — refusing to gate against foreign ratios. Record a \
                 host baseline with `weavepy-bench run --update-baseline` and commit it as \
                 baselines/bench-{host_platform}.json"
            )),
            None => Err(format!(
                "baseline has no recorded platform (pre-v4 file?) — refusing to gate. \
                 Re-record it with `weavepy-bench run --update-baseline` on a \
                 {host_platform} host"
            )),
        }
    }

    /// Render as a markdown table — what the CLI prints when run
    /// without `--json`.
    pub fn to_markdown(&self) -> String {
        use std::fmt::Write;
        let has_interp = self.rows.iter().any(|r| r.interp.is_some());
        let has_base = self.rows.iter().any(|r| r.base.is_some());
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# WeavePy bench (host: `{}`, created: `{}`)",
            self.host, self.created_at
        );
        let _ = writeln!(out);
        let has_rss = self.rows.iter().any(|r| r.weavepy.max_rss_bytes.is_some());
        let (rss_head, rss_bars) = if has_rss {
            (" max RSS | ×RSS |", "---|---|")
        } else {
            ("", "")
        };
        let (base_head, base_bars) = if has_base {
            (" merge-base | ×base (PR/base) |", "---|---|")
        } else {
            ("", "")
        };
        if has_interp {
            let _ = writeln!(
                out,
                "| fixture | work | WeavePy |{base_head} WeavePy (interp) | CPython | ×CPython (lower is better) | ×CPython (interp) |{rss_head}"
            );
            let _ = writeln!(out, "|---|---|---|{base_bars}---|---|---|---|{rss_bars}");
        } else {
            let _ = writeln!(
                out,
                "| fixture | work | WeavePy |{base_head} CPython | ×CPython (lower is better) |{rss_head}"
            );
            let _ = writeln!(out, "|---|---|---|{base_bars}---|---|{rss_bars}");
        }
        for r in &self.rows {
            let wp = format_ns(r.weavepy.median_ns);
            let cp = match &r.cpython {
                Some(c) => format_ns(c.median_ns),
                None => "-".to_owned(),
            };
            let ratio = match r.ratio {
                Some(x) => format!("{x:.2}×"),
                None => "-".to_owned(),
            };
            let base_cells = if has_base {
                let b = match &r.base {
                    Some(b) => format_ns(b.median_ns),
                    None => "-".to_owned(),
                };
                let br = match r.base_ratio {
                    Some(x) => format!("{x:.3}×"),
                    None => "-".to_owned(),
                };
                format!(" {b} | {br} |")
            } else {
                String::new()
            };
            let rss_cells = if has_rss {
                let rss = match r.weavepy.max_rss_bytes {
                    Some(b) => format_bytes(b),
                    None => "-".to_owned(),
                };
                let mratio = match r.memory_ratio {
                    Some(x) => format!("{x:.2}×"),
                    None => "-".to_owned(),
                };
                format!(" {rss} | {mratio} |")
            } else {
                String::new()
            };
            if has_interp {
                let interp = match &r.interp {
                    Some(j) => format_ns(j.median_ns),
                    None => "-".to_owned(),
                };
                let iratio = match r.interp_ratio {
                    Some(x) => format!("{x:.2}×"),
                    None => "-".to_owned(),
                };
                let _ = writeln!(
                    out,
                    "| {} | {} | {} |{base_cells} {} | {} | {} | {} |{rss_cells}",
                    r.name, r.work, wp, interp, cp, ratio, iratio
                );
            } else {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} |{base_cells} {} | {} |{rss_cells}",
                    r.name, r.work, wp, cp, ratio
                );
            }
        }
        if let Some(g) = self.geomean_ratio {
            let _ = writeln!(out);
            let _ = writeln!(out, "Geometric mean: **{g:.2}× CPython**");
        }
        if let Some(g) = self.interp_geomean_ratio {
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "Geometric mean (interpreter only, `WEAVEPY_JIT=0`): **{g:.2}× CPython**"
            );
        }
        if let Some(g) = self.base_geomean() {
            let _ = writeln!(out);
            let _ = writeln!(out, "Geometric mean vs merge-base: **{g:.3}×** (PR/base)");
        }
        out
    }

    /// Geometric mean of the per-fixture PR/merge-base ratios (A/B
    /// gate mode); `None` when no row carries a base leg.
    pub fn base_geomean(&self) -> Option<f64> {
        let ratios: Vec<f64> = self.rows.iter().filter_map(|r| r.base_ratio).collect();
        (!ratios.is_empty()).then(|| stats::geometric_mean(&ratios))
    }

    /// The A/B gate (RFC 0058 addendum): compare the PR binary
    /// against the merge-base binary measured interleaved on the
    /// same machine, and return one regression string per problem.
    /// Machine skew cancels in the PR/base ratio, so the threshold
    /// can sit well below the cross-machine baseline envelope. The
    /// suite geomean of PR/base ratios is gated with the same
    /// threshold — it catches broad regressions that stay under the
    /// per-fixture bar.
    pub fn ab_regressions(&self, pct_threshold: f64) -> Vec<String> {
        let factor = 1.0 + pct_threshold / 100.0;
        let mut out = Vec::new();
        for r in &self.rows {
            if let Some(br) = r.base_ratio {
                if br > factor {
                    out.push(format!(
                        "{}: {:.3}× vs merge-base ({:+.1}%)",
                        r.name,
                        br,
                        100.0 * (br - 1.0),
                    ));
                }
            }
        }
        if let Some(g) = self.base_geomean() {
            if g > factor {
                out.push(format!(
                    "geomean: {:.3}× vs merge-base ({:+.1}%)",
                    g,
                    100.0 * (g - 1.0),
                ));
            }
        }
        out
    }

    /// Names of fixtures whose row fails the A/B per-row test — what
    /// the gate's noise-rejection retry re-measures in A/B mode.
    pub fn ab_regressed_fixture_names(&self, pct_threshold: f64) -> Vec<String> {
        let factor = 1.0 + pct_threshold / 100.0;
        self.rows
            .iter()
            .filter(|r| r.base_ratio.is_some_and(|br| br > factor))
            .map(|r| r.name.clone())
            .collect()
    }

    /// Compare against a baseline [`Report`] and return one
    /// regression string per problem. Empty vec = gate passes.
    ///
    /// Per fixture the WeavePy/CPython **ratio** is compared when
    /// both reports carry one (host-independent); otherwise the
    /// absolute WeavePy median is the fallback (only meaningful on
    /// the host that produced the baseline, e.g. `--no-cpython`
    /// local runs). Fixtures with no baseline row fail the gate —
    /// new fixtures must be baselined in the same change. The suite
    /// geometric mean is gated with the same threshold.
    pub fn regressions(&self, baseline: &Report, pct_threshold: f64) -> Vec<String> {
        let mut out = Vec::new();
        let factor = 1.0 + pct_threshold / 100.0;
        for new in &self.rows {
            let Some(old) = baseline.rows.iter().find(|r| r.name == new.name) else {
                out.push(format!(
                    "{}: no baseline row — run `weavepy-bench run --update-baseline` and commit it",
                    new.name
                ));
                continue;
            };
            if let Some(msg) = row_regression(new, old, factor) {
                out.push(msg);
            }
        }
        if let (Some(ng), Some(og)) = (self.geomean_ratio, baseline.geomean_ratio) {
            if og > 0.0 && ng > og * factor {
                out.push(format!(
                    "geomean: {:.2}× -> {:.2}× vs CPython ({:+.1}%)",
                    og,
                    ng,
                    100.0 * (ng - og) / og,
                ));
            }
        }
        if let (Some(ng), Some(og)) = (self.interp_geomean_ratio, baseline.interp_geomean_ratio) {
            if og > 0.0 && ng > og * factor {
                out.push(format!(
                    "geomean (interp): {:.2}× -> {:.2}× vs CPython ({:+.1}%)",
                    og,
                    ng,
                    100.0 * (ng - og) / og,
                ));
            }
        }
        out
    }

    /// Names of fixtures whose row fails the same per-row test as
    /// [`Self::regressions`] — what `gate`'s noise-rejection retry
    /// re-measures. Excludes the geomean entry (not a fixture) and
    /// missing-baseline rows (re-running can't produce a baseline).
    pub fn regressed_fixture_names(&self, baseline: &Report, pct_threshold: f64) -> Vec<String> {
        let factor = 1.0 + pct_threshold / 100.0;
        self.rows
            .iter()
            .filter(|new| {
                baseline
                    .rows
                    .iter()
                    .find(|r| r.name == new.name)
                    .is_some_and(|old| row_regression(new, old, factor).is_some())
            })
            .map(|r| r.name.clone())
            .collect()
    }
}

/// The per-fixture gate test: `Some(description)` when `new` regressed
/// past `factor` against the baseline row `old`. Ratios compare when
/// both rows carry one (host-independent); otherwise the absolute
/// WeavePy median is the fallback.
fn row_regression(new: &Row, old: &Row, factor: f64) -> Option<String> {
    // RFC 0077 WS1: the interpreter-only leg is gated too, whenever
    // both rows measured it (baselines predating the column simply
    // don't gate it yet).
    if let (Some(nr), Some(or)) = (new.interp_ratio, old.interp_ratio) {
        if or > 0.0 && nr > or * factor {
            return Some(format!(
                "{}: interp ratio {:.2}× -> {:.2}× vs CPython ({:+.1}%)",
                new.name,
                or,
                nr,
                100.0 * (nr - or) / or,
            ));
        }
    }
    match (new.ratio, old.ratio) {
        (Some(nr), Some(or)) if or > 0.0 => (nr > or * factor).then(|| {
            format!(
                "{}: ratio {:.2}× -> {:.2}× vs CPython ({:+.1}%)",
                new.name,
                or,
                nr,
                100.0 * (nr - or) / or,
            )
        }),
        _ => (old.weavepy.median_ns > 0.0
            && new.weavepy.median_ns > old.weavepy.median_ns * factor)
            .then(|| {
                format!(
                    "{}: median {} -> {} ({:+.1}%; absolute fallback — no ratio in baseline)",
                    new.name,
                    format_ns(old.weavepy.median_ns),
                    format_ns(new.weavepy.median_ns),
                    100.0 * (new.weavepy.median_ns - old.weavepy.median_ns) / old.weavepy.median_ns,
                )
            }),
    }
}

fn format_bytes(b: u64) -> String {
    let b = b as f64;
    if b < 1024.0 * 1024.0 {
        format!("{:.0}KiB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1}MiB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.2}GiB", b / (1024.0 * 1024.0 * 1024.0))
    }
}

fn format_ns(ns: f64) -> String {
    if ns < 1_000.0 {
        format!("{ns:.0}ns")
    } else if ns < 1_000_000.0 {
        format!("{:.1}µs", ns / 1_000.0)
    } else if ns < 1_000_000_000.0 {
        format!("{:.1}ms", ns / 1_000_000.0)
    } else {
        format!("{:.2}s", ns / 1_000_000_000.0)
    }
}

fn hostname_or_unknown() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".to_owned())
}

fn now_rfc3339() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| format!("ts={}", d.as_secs()))
        .unwrap_or_else(|_| "ts=0".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runset(median: f64) -> RunSet {
        RunSet::from_samples_ns(&[median])
    }

    fn row(name: &str, weavepy_ns: f64, cpython_ns: Option<f64>) -> Row {
        Row::new(
            name.to_owned(),
            1,
            runset(weavepy_ns),
            cpython_ns.map(runset),
            None,
        )
    }

    #[test]
    fn ratio_and_geomean_computed() {
        let report = Report::new(vec![
            row("a", 200.0, Some(100.0)),
            row("b", 800.0, Some(100.0)),
        ]);
        assert_eq!(report.rows[0].ratio, Some(2.0));
        assert_eq!(report.rows[1].ratio, Some(8.0));
        let g = report.geomean_ratio.unwrap();
        assert!((g - 4.0).abs() < 1e-9, "geomean of 2 and 8 is 4, got {g}");
    }

    #[test]
    fn gate_flags_ratio_regression_not_host_speed() {
        // Same ratio on a 2x slower host: no regression.
        let baseline = Report::new(vec![row("a", 200.0, Some(100.0))]);
        let slower_host = Report::new(vec![row("a", 400.0, Some(200.0))]);
        assert!(slower_host.regressions(&baseline, 10.0).is_empty());

        // Ratio got 50% worse: regression.
        let worse = Report::new(vec![row("a", 300.0, Some(100.0))]);
        let regs = worse.regressions(&baseline, 10.0);
        assert_eq!(regs.len(), 2, "row + geomean should both fire: {regs:?}");
    }

    #[test]
    fn gate_fails_unbaselined_fixture() {
        let baseline = Report::new(vec![row("a", 200.0, Some(100.0))]);
        let with_new = Report::new(vec![
            row("a", 200.0, Some(100.0)),
            row("brand_new", 100.0, Some(100.0)),
        ]);
        let regs = with_new.regressions(&baseline, 10.0);
        assert_eq!(regs.len(), 1);
        assert!(regs[0].contains("brand_new"));
    }

    #[test]
    fn new_reports_stamp_host_platform() {
        let report = Report::new(vec![]);
        assert_eq!(
            report.platform.as_deref(),
            Some(crate::fixtures::platform_key().as_str())
        );
        assert_eq!(report.version, 6);
    }

    /// RFC 0077 WS1: the interpreter-only leg is gated when both rows
    /// carry it, and ignored (not failed) against a baseline that
    /// predates the column.
    #[test]
    fn interp_ratio_is_gated_when_both_rows_carry_it() {
        let mk = |interp_ns: Option<f64>| {
            Row::new(
                "a".into(),
                1,
                RunSet::from_samples_ns(&[100.0]),
                Some(RunSet::from_samples_ns(&[100.0])),
                interp_ns.map(|ns| RunSet::from_samples_ns(&[ns])),
            )
        };
        let baseline = Report::new(vec![mk(Some(300.0))]);
        assert_eq!(baseline.rows[0].interp_ratio, Some(3.0));
        assert!((baseline.interp_geomean_ratio.unwrap() - 3.0).abs() < 1e-9);
        let regressed = Report::new(vec![mk(Some(400.0))]);
        let regs = regressed.regressions(&baseline, 10.0);
        assert_eq!(regs.len(), 2, "{regs:?}");
        assert!(regs[0].contains("interp ratio 3.00× -> 4.00×"), "{regs:?}");
        assert!(regs[1].contains("geomean (interp)"), "{regs:?}");
        let old_baseline = Report::new(vec![mk(None)]);
        assert!(regressed.regressions(&old_baseline, 10.0).is_empty());
    }

    #[test]
    fn gate_refuses_platform_mismatch() {
        let mut baseline = Report::new(vec![row("a", 200.0, Some(100.0))]);
        baseline.platform = Some("macos-aarch64".to_owned());
        let err = baseline.check_platform("linux-x86_64").unwrap_err();
        assert!(err.contains("macos-aarch64"), "{err}");
        assert!(err.contains("linux-x86_64"), "{err}");
        assert!(baseline.check_platform("macos-aarch64").is_ok());
    }

    #[test]
    fn baseline_without_platform_refused() {
        let mut baseline = Report::new(vec![]);
        baseline.platform = None;
        let err = baseline.check_platform("linux-x86_64").unwrap_err();
        assert!(err.contains("no recorded platform"), "{err}");
    }

    fn ab_row(name: &str, pr_ns: f64, base_ns: f64) -> Row {
        row(name, pr_ns, Some(100.0)).with_base(Some(runset(base_ns)))
    }

    #[test]
    fn ab_retries_compare_each_binarys_best() {
        let first = ab_row("fib", 140.0, 100.0);
        assert_eq!(
            first
                .clone()
                .best_of(ab_row("fib", 101.0, 100.0))
                .base_ratio,
            Some(1.01)
        );
        // A slow run of the base alone clears nothing.
        assert_eq!(
            first
                .clone()
                .best_of(ab_row("fib", 140.0, 150.0))
                .base_ratio,
            Some(1.4)
        );
        // Nor does a slowdown that every try shows.
        assert_eq!(
            first.best_of(ab_row("fib", 130.0, 100.0)).base_ratio,
            Some(1.3)
        );
    }

    #[test]
    fn ab_gate_flags_relative_regression_only() {
        // 5% slower than merge-base: passes a 15% gate.
        let ok = Report::new(vec![ab_row("a", 105.0, 100.0)]);
        assert!(ok.ab_regressions(15.0).is_empty());
        // 30% slower: per-fixture and geomean both fire.
        let bad = Report::new(vec![ab_row("a", 130.0, 100.0)]);
        let regs = bad.ab_regressions(15.0);
        assert_eq!(regs.len(), 2, "{regs:?}");
        assert!(regs[0].contains("a:"), "{regs:?}");
        assert!(regs[1].contains("geomean"), "{regs:?}");
    }

    #[test]
    fn ab_geomean_catches_broad_under_threshold_regression() {
        // Every fixture 12% slower — each under a 15% per-fixture
        // bar, but the suite geomean (also 1.12×) fires at 10%.
        let rows: Vec<Row> = (0..5)
            .map(|i| ab_row(&format!("f{i}"), 112.0, 100.0))
            .collect();
        let report = Report::new(rows);
        let regs = report.ab_regressions(10.0);
        assert!(
            regs.iter().any(|r| r.contains("geomean")),
            "geomean should fire: {regs:?}"
        );
    }

    #[test]
    fn ab_row_without_base_leg_is_skipped() {
        // A fixture the merge-base binary couldn't run carries no
        // base leg — it must not fail the A/B gate.
        let report = Report::new(vec![
            ab_row("old", 100.0, 100.0),
            row("brand_new", 100.0, Some(100.0)), // no base leg
        ]);
        assert!(report.ab_regressions(15.0).is_empty());
        assert_eq!(report.ab_regressed_fixture_names(15.0).len(), 0);
    }

    #[test]
    fn base_fields_absent_from_non_ab_serialization() {
        // `--update-baseline` serializes rows from `run_suite`, which
        // never attaches a base leg — the committed baseline schema
        // must stay byte-identical to pre-A/B files. And old baseline
        // files (no base fields at all) must keep deserializing.
        let report = Report::new(vec![row("a", 100.0, Some(100.0))]);
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("\"base\""), "{json}");
        assert!(!json.contains("base_ratio"), "{json}");
        let back: Report = serde_json::from_str(&json).unwrap();
        assert!(back.rows[0].base.is_none());
        assert!(back.rows[0].base_ratio.is_none());
    }

    #[test]
    fn gate_absolute_fallback_without_ratios() {
        let baseline = Report::new(vec![row("a", 200.0, None)]);
        let ok = Report::new(vec![row("a", 210.0, None)]);
        assert!(ok.regressions(&baseline, 10.0).is_empty());
        let bad = Report::new(vec![row("a", 300.0, None)]);
        assert_eq!(bad.regressions(&baseline, 10.0).len(), 1);
    }
}
