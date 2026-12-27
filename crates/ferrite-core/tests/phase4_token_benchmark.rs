use ferrite_core::benchmark::run_token_benchmark_suite;

#[test]
fn token_economy_benchmark_achieves_at_least_65_percent_overall_reduction() {
    let report = run_token_benchmark_suite().expect("benchmark suite should run");
    assert_eq!(report.cases.len(), 5);

    for case in &report.cases {
        assert!(
            case.ferrite_v2_tokens < case.baseline_tokens,
            "Scenario '{}' did not save tokens: baseline={}, v2={}",
            case.name,
            case.baseline_tokens,
            case.ferrite_v2_tokens
        );
    }

    assert!(
        report.overall_reduction_pct >= 65.0,
        "Expected >= 65% overall token reduction, got {:.1}%:\n{}",
        report.overall_reduction_pct,
        report.format_markdown_table()
    );
}
