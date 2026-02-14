use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand, ValueEnum};
use fancy_regex::Regex;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(name = "llm-api-bench")]
#[command(about = "Benchmark LLM APIs from suite files", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    Run(RunArgs),
    Report(ReportArgs),
}

#[derive(Parser, Debug)]
struct RunArgs {
    #[arg(long)]
    suite: PathBuf,
    #[arg(long, value_enum)]
    provider: Option<ProviderKind>,
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    endpoint: Option<String>,
    #[arg(long)]
    api_key_env: Option<String>,
    #[arg(long, default_value_t = 30_000)]
    timeout_ms: u64,
    #[arg(long, default_value_t = 2)]
    max_retries: u32,
    #[arg(long, default_value_t = 1)]
    concurrency: usize,
    #[arg(long, default_value_t = 10)]
    runs_per_case: u32,
    #[arg(long, default_value = "artifacts")]
    out_dir: PathBuf,
    #[arg(long)]
    print_response: bool,
    #[arg(long, default_value_t = 200)]
    response_max_chars: usize,
}

#[derive(Parser, Debug)]
struct ReportArgs {
    #[arg(long)]
    input: PathBuf,
    #[arg(long, value_enum, default_value_t = ReportFormat::Md)]
    format: ReportFormat,
    #[arg(long)]
    output: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReportFormat {
    Md,
    Json,
    Csv,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum ProviderKind {
    Openai,
    Lmstudio,
    Ollama,
    Gemini,
    Claude,
}

#[derive(Debug, Deserialize)]
struct SuiteFile {
    suite: SuiteMeta,
    cases: Vec<CaseDef>,
}

#[derive(Debug, Deserialize)]
struct SuiteMeta {
    name: String,
    description: Option<String>,
    defaults: Option<SuiteDefaults>,
}

#[derive(Debug, Deserialize, Default)]
struct SuiteDefaults {
    provider: Option<String>,
    endpoint: Option<String>,
    model: Option<String>,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct CaseDef {
    id: String,
    category: Option<String>,
    prompt: String,
    expected: Option<String>,
    assertion: Option<AssertionDef>,
    provider: Option<String>,
    model: Option<String>,
    endpoint: Option<String>,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct AssertionDef {
    #[serde(rename = "type")]
    kind: String,
    pattern: Option<String>,
    field: Option<String>,
    value: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct RunRecord {
    suite_name: String,
    case_id: String,
    category: Option<String>,
    #[serde(default = "default_attempt")]
    attempt: u32,
    request_text: Option<String>,
    provider: ProviderKind,
    model: String,
    request_start_at: DateTime<Utc>,
    first_byte_at: DateTime<Utc>,
    response_end_at: DateTime<Utc>,
    latency_ms_total: u64,
    latency_ms_ttfb: u64,
    status_code: Option<u16>,
    success: bool,
    error_kind: Option<String>,
    error_message: Option<String>,
    pass: Option<bool>,
    score: Option<f64>,
    response_text: Option<String>,
    response_json: Option<Value>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

fn default_attempt() -> u32 {
    1
}

#[derive(Debug)]
struct ProviderConfig {
    provider: ProviderKind,
    base_url: String,
    endpoint: Option<String>,
    model: String,
    api_key: Option<String>,
    temperature: f64,
    max_tokens: u32,
}

#[derive(Debug)]
struct ProviderResponse {
    status_code: u16,
    response_text: String,
    response_json: Value,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
    latency_ms_ttfb: u64,
    latency_ms_total: u64,
}

#[derive(Debug)]
struct ProviderFailure {
    status_code: Option<u16>,
    kind: String,
    message: String,
    latency_ms_ttfb: Option<u64>,
    latency_ms_total: u64,
}

#[derive(Debug)]
struct EvalResult {
    pass: bool,
    score: f64,
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run(args) => run_suite(args).await,
        Command::Report(args) => run_report(args),
    }
}

async fn run_suite(args: RunArgs) -> Result<()> {
    if args.concurrency != 1 {
        eprintln!(
            "warn: current implementation runs sequentially; ignoring --concurrency={}",
            args.concurrency
        );
    }
    if args.max_retries > 0 {
        eprintln!(
            "warn: current implementation does not retry yet; ignoring --max-retries={}",
            args.max_retries
        );
    }

    let suite = load_suite(&args.suite)?;
    if suite.cases.is_empty() {
        bail!("suite has no cases: {}", args.suite.display());
    }
    if let Some(desc) = &suite.suite.description {
        println!("suite: {} ({desc})", suite.suite.name);
    } else {
        println!("suite: {}", suite.suite.name);
    }

    let timeout = Duration::from_millis(args.timeout_ms);
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .context("failed to build HTTP client")?;

    fs::create_dir_all(&args.out_dir)
        .with_context(|| format!("failed to create out dir: {}", args.out_dir.display()))?;

    let mut records = Vec::with_capacity(suite.cases.len() * args.runs_per_case as usize);
    let mut had_errors = false;

    for case in &suite.cases {
        let provider_cfg = resolve_provider_config(&suite, case, &args)?;
        for attempt in 1..=args.runs_per_case {
            let request_start_at = Utc::now();
            let request_start = Instant::now();
            let run_result =
                call_provider(&client, &provider_cfg, &case.prompt, request_start).await;

            let record = match run_result {
                Ok(resp) => {
                    let first_byte_at = request_start_at
                        + chrono::Duration::milliseconds(resp.latency_ms_ttfb as i64);
                    let response_end_at = request_start_at
                        + chrono::Duration::milliseconds(resp.latency_ms_total as i64);
                    let eval = evaluate_assertion(case, &resp.response_text)?;
                    if args.print_response {
                        print_case_response(
                            case,
                            attempt,
                            &resp.response_text,
                            args.response_max_chars,
                        );
                    }

                    RunRecord {
                        suite_name: suite.suite.name.clone(),
                        case_id: case.id.clone(),
                        category: case.category.clone(),
                        attempt,
                        request_text: Some(case.prompt.clone()),
                        provider: provider_cfg.provider,
                        model: provider_cfg.model.clone(),
                        request_start_at,
                        first_byte_at,
                        response_end_at,
                        latency_ms_total: resp.latency_ms_total,
                        latency_ms_ttfb: resp.latency_ms_ttfb,
                        status_code: Some(resp.status_code),
                        success: true,
                        error_kind: None,
                        error_message: None,
                        pass: eval.as_ref().map(|e| e.pass),
                        score: eval.as_ref().map(|e| e.score),
                        response_text: Some(resp.response_text),
                        response_json: Some(resp.response_json),
                        input_tokens: resp.input_tokens,
                        output_tokens: resp.output_tokens,
                        total_tokens: resp.total_tokens,
                    }
                }
                Err(failure) => {
                    had_errors = true;
                    let ttfb = failure.latency_ms_ttfb.unwrap_or(failure.latency_ms_total);
                    let first_byte_at =
                        request_start_at + chrono::Duration::milliseconds(ttfb as i64);
                    let response_end_at = request_start_at
                        + chrono::Duration::milliseconds(failure.latency_ms_total as i64);
                    RunRecord {
                        suite_name: suite.suite.name.clone(),
                        case_id: case.id.clone(),
                        category: case.category.clone(),
                        attempt,
                        request_text: Some(case.prompt.clone()),
                        provider: provider_cfg.provider,
                        model: provider_cfg.model.clone(),
                        request_start_at,
                        first_byte_at,
                        response_end_at,
                        latency_ms_total: failure.latency_ms_total,
                        latency_ms_ttfb: ttfb,
                        status_code: failure.status_code,
                        success: false,
                        error_kind: Some(failure.kind),
                        error_message: Some(failure.message),
                        pass: None,
                        score: None,
                        response_text: None,
                        response_json: None,
                        input_tokens: None,
                        output_tokens: None,
                        total_tokens: None,
                    }
                }
            };

            records.push(record);
        }
    }

    let output_file = write_jsonl(&args.out_dir, &suite.suite.name, &records)?;
    print_summary(&records, &output_file);

    if had_errors {
        bail!("one or more cases failed");
    }
    Ok(())
}

fn run_report(args: ReportArgs) -> Result<()> {
    let records = load_records_from_jsonl(&args.input)?;
    if records.is_empty() {
        bail!("input has no records: {}", args.input.display());
    }

    let output_path = resolve_report_output_path(&args)?;
    let report_body = match args.format {
        ReportFormat::Md => build_markdown_report(&records),
        ReportFormat::Json => build_json_report(&records)?,
        ReportFormat::Csv => build_csv_report(&records),
    };

    fs::write(&output_path, report_body)
        .with_context(|| format!("failed to write report: {}", output_path.display()))?;
    println!("report: {}", output_path.display());
    Ok(())
}

fn load_records_from_jsonl(path: &Path) -> Result<Vec<RunRecord>> {
    let body =
        fs::read_to_string(path).with_context(|| format!("failed to read: {}", path.display()))?;
    let mut records = Vec::new();
    for (i, line) in body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: RunRecord = serde_json::from_str(trimmed)
            .with_context(|| format!("invalid jsonl line {} in {}", i + 1, path.display()))?;
        records.push(rec);
    }
    Ok(records)
}

fn resolve_report_output_path(args: &ReportArgs) -> Result<PathBuf> {
    if let Some(path) = args.output.clone() {
        return Ok(path);
    }

    let stem = args
        .input
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("invalid input filename: {}", args.input.display()))?;
    let ext = match args.format {
        ReportFormat::Md => "md",
        ReportFormat::Json => "json",
        ReportFormat::Csv => "csv",
    };
    let filename = format!("{stem}.report.{ext}");
    Ok(args.input.with_file_name(filename))
}

#[derive(Debug)]
struct SummaryStats {
    total_runs: usize,
    unique_cases: usize,
    success_runs: usize,
    failed_runs: usize,
    success_rate: f64,
    avg_score: Option<f64>,
    lat_total: Vec<u64>,
    lat_ttfb: Vec<u64>,
}

#[derive(Debug)]
struct LatencyStats {
    avg: f64,
    p50: u64,
    p95: u64,
    p99: u64,
    max: u64,
}

fn summarize(records: &[RunRecord]) -> SummaryStats {
    let total_runs = records.len();
    let unique_cases = records
        .iter()
        .map(|r| r.case_id.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    let success_runs = records.iter().filter(|r| r.success).count();
    let failed_runs = total_runs.saturating_sub(success_runs);
    let success_rate = if total_runs == 0 {
        0.0
    } else {
        success_runs as f64 / total_runs as f64
    };

    let scores: Vec<f64> = records.iter().filter_map(|r| r.score).collect();
    let avg_score = if scores.is_empty() {
        None
    } else {
        Some(scores.iter().sum::<f64>() / scores.len() as f64)
    };

    let mut lat_total: Vec<u64> = records
        .iter()
        .filter(|r| r.success)
        .map(|r| r.latency_ms_total)
        .collect();
    lat_total.sort_unstable();
    let mut lat_ttfb: Vec<u64> = records
        .iter()
        .filter(|r| r.success)
        .map(|r| r.latency_ms_ttfb)
        .collect();
    lat_ttfb.sort_unstable();

    SummaryStats {
        total_runs,
        unique_cases,
        success_runs,
        failed_runs,
        success_rate,
        avg_score,
        lat_total,
        lat_ttfb,
    }
}

fn calc_latency_stats(values: &[u64]) -> Option<LatencyStats> {
    if values.is_empty() {
        return None;
    }
    let avg = values.iter().sum::<u64>() as f64 / values.len() as f64;
    Some(LatencyStats {
        avg,
        p50: percentile(values, 0.50),
        p95: percentile(values, 0.95),
        p99: percentile(values, 0.99),
        max: *values.last().unwrap_or(&0),
    })
}

#[derive(Debug)]
struct CaseAggregateStats<'a> {
    case_id: String,
    category: Option<String>,
    provider: ProviderKind,
    model: String,
    total_runs: usize,
    success_runs: usize,
    failed_runs: usize,
    avg_total_ms: Option<f64>,
    median_total_ms: Option<u64>,
    avg_ttfb_ms: Option<f64>,
    median_ttfb_ms: Option<u64>,
    avg_score: Option<f64>,
    median_score: Option<f64>,
    representative: Option<&'a RunRecord>,
}

fn build_case_aggregates(records: &[RunRecord]) -> Vec<CaseAggregateStats<'_>> {
    let mut grouped: BTreeMap<(String, String, String), Vec<&RunRecord>> = BTreeMap::new();
    for r in records {
        let key = (
            r.case_id.clone(),
            provider_label(r.provider).to_string(),
            r.model.clone(),
        );
        grouped.entry(key).or_default().push(r);
    }

    let mut out = Vec::with_capacity(grouped.len());
    for (_k, rows) in grouped {
        let first = rows[0];
        let total_runs = rows.len();
        let success_runs = rows.iter().filter(|r| r.success).count();
        let failed_runs = total_runs.saturating_sub(success_runs);

        let mut lat_total_success: Vec<u64> = rows
            .iter()
            .filter(|r| r.success)
            .map(|r| r.latency_ms_total)
            .collect();
        lat_total_success.sort_unstable();
        let mut lat_ttfb_success: Vec<u64> = rows
            .iter()
            .filter(|r| r.success)
            .map(|r| r.latency_ms_ttfb)
            .collect();
        lat_ttfb_success.sort_unstable();

        let avg_total_ms = if lat_total_success.is_empty() {
            None
        } else {
            Some(lat_total_success.iter().sum::<u64>() as f64 / lat_total_success.len() as f64)
        };
        let median_total_ms = if lat_total_success.is_empty() {
            None
        } else {
            Some(percentile(&lat_total_success, 0.50))
        };
        let avg_ttfb_ms = if lat_ttfb_success.is_empty() {
            None
        } else {
            Some(lat_ttfb_success.iter().sum::<u64>() as f64 / lat_ttfb_success.len() as f64)
        };
        let median_ttfb_ms = if lat_ttfb_success.is_empty() {
            None
        } else {
            Some(percentile(&lat_ttfb_success, 0.50))
        };

        let mut scores: Vec<f64> = rows.iter().filter_map(|r| r.score).collect();
        let avg_score = if scores.is_empty() {
            None
        } else {
            Some(scores.iter().sum::<f64>() / scores.len() as f64)
        };
        let median_score = if scores.is_empty() {
            None
        } else {
            scores.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
            Some(percentile_f64(&scores, 0.50))
        };

        out.push(CaseAggregateStats {
            case_id: first.case_id.clone(),
            category: first.category.clone(),
            provider: first.provider,
            model: first.model.clone(),
            total_runs,
            success_runs,
            failed_runs,
            avg_total_ms,
            median_total_ms,
            avg_ttfb_ms,
            median_ttfb_ms,
            avg_score,
            median_score,
            representative: select_median_representative(&rows),
        });
    }
    out
}

fn select_median_representative<'a>(rows: &[&'a RunRecord]) -> Option<&'a RunRecord> {
    let success_rows: Vec<&RunRecord> = rows.iter().copied().filter(|r| r.success).collect();
    let pool: Vec<&RunRecord> = if success_rows.is_empty() {
        rows.to_vec()
    } else {
        success_rows
    };
    if pool.is_empty() {
        return None;
    }

    let mut latencies: Vec<u64> = pool.iter().map(|r| r.latency_ms_total).collect();
    latencies.sort_unstable();
    let median = percentile(&latencies, 0.50);

    pool.into_iter().min_by(|a, b| {
        let da = a.latency_ms_total.abs_diff(median);
        let db = b.latency_ms_total.abs_diff(median);
        da.cmp(&db)
            .then(a.attempt.cmp(&b.attempt))
            .then(a.request_start_at.cmp(&b.request_start_at))
    })
}

fn build_markdown_report(records: &[RunRecord]) -> String {
    let summary = summarize(records);
    let case_aggs = build_case_aggregates(records);
    let suite_name = &records[0].suite_name;
    let generated_at = Utc::now().to_rfc3339();

    let mut providers = BTreeSet::new();
    let mut models = BTreeSet::new();
    for r in records {
        providers.insert(provider_label(r.provider).to_string());
        models.insert(r.model.clone());
    }

    let mut md = String::new();
    md.push_str("# LLM API Bench Report\n\n");
    md.push_str(&format!("- Generated At: `{generated_at}`\n"));
    md.push_str(&format!("- Suite: `{}`\n", escape_md(suite_name)));
    md.push_str(&format!(
        "- Providers: `{}`\n",
        escape_md(&providers.into_iter().collect::<Vec<_>>().join(", "))
    ));
    md.push_str(&format!(
        "- Models: `{}`\n\n",
        escape_md(&models.into_iter().collect::<Vec<_>>().join(", "))
    ));

    md.push_str("## Summary\n\n");
    md.push_str("| metric | value |\n");
    md.push_str("| --- | --- |\n");
    md.push_str(&format!("| total_runs | {} |\n", summary.total_runs));
    md.push_str(&format!("| unique_cases | {} |\n", summary.unique_cases));
    md.push_str(&format!("| success_runs | {} |\n", summary.success_runs));
    md.push_str(&format!("| failed_runs | {} |\n", summary.failed_runs));
    md.push_str(&format!(
        "| success_run_rate | {:.2}% |\n",
        summary.success_rate * 100.0
    ));
    if let Some(score) = summary.avg_score {
        md.push_str(&format!("| avg_score | {:.3} |\n", score));
    } else {
        md.push_str("| avg_score | n/a |\n");
    }
    md.push('\n');

    md.push_str("## Latency\n\n");
    md.push_str("| metric | avg | p50 | p95 | p99 | max |\n");
    md.push_str("| --- | --- | --- | --- | --- | --- |\n");
    append_latency_row(
        &mut md,
        "latency_total_ms",
        calc_latency_stats(&summary.lat_total),
    );
    append_latency_row(
        &mut md,
        "latency_ttfb_ms",
        calc_latency_stats(&summary.lat_ttfb),
    );
    md.push('\n');

    md.push_str("## Case Results\n\n");
    md.push_str("| case_id | provider | model | runs | success_runs | failed_runs | avg_total_ms | median_total_ms | avg_ttfb_ms | median_ttfb_ms | avg_score | median_score |\n");
    md.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
    for c in &case_aggs {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            escape_md(&c.case_id),
            provider_label(c.provider),
            escape_md(&c.model),
            c.total_runs,
            c.success_runs,
            c.failed_runs,
            opt_f64_1(c.avg_total_ms),
            opt_u64(c.median_total_ms),
            opt_f64_1(c.avg_ttfb_ms),
            opt_u64(c.median_ttfb_ms),
            opt_f64_3(c.avg_score),
            opt_f64_3(c.median_score),
        ));
    }
    md.push('\n');

    md.push_str("## Request / Response\n\n");
    for c in &case_aggs {
        let Some(r) = c.representative else {
            continue;
        };
        md.push_str(&format!("### {}\n\n", escape_md(&r.case_id)));
        md.push_str(&format!(
            "- provider: `{}`\n- model: `{}`\n- representative_attempt: `{}` (closest to median `latency_ms_total`)\n- success: `{}`\n\n",
            provider_label(r.provider),
            escape_md(&r.model),
            r.attempt,
            if r.success { "true" } else { "false" }
        ));

        md.push_str("#### Request\n\n");
        match r.request_text.as_deref() {
            Some(req) => md.push_str(&md_code_block(req)),
            None => md.push_str("_not recorded in this run_\n\n"),
        }

        md.push_str("#### Response\n\n");
        match r.response_text.as_deref() {
            Some(resp) => md.push_str(&md_code_block(resp)),
            None => md.push_str("_no response text_\n\n"),
        }

        if let Some(err) = r.error_message.as_deref() {
            md.push_str("#### Error\n\n");
            md.push_str(&md_code_block(err));
        }
    }

    md
}

fn append_latency_row(md: &mut String, label: &str, stats: Option<LatencyStats>) {
    if let Some(s) = stats {
        md.push_str(&format!(
            "| {} | {:.1} | {} | {} | {} | {} |\n",
            label, s.avg, s.p50, s.p95, s.p99, s.max
        ));
    } else {
        md.push_str(&format!("| {} | n/a | n/a | n/a | n/a | n/a |\n", label));
    }
}

fn build_json_report(records: &[RunRecord]) -> Result<String> {
    let summary = summarize(records);
    let case_aggs = build_case_aggregates(records);
    let total_latency = calc_latency_stats(&summary.lat_total);
    let ttfb_latency = calc_latency_stats(&summary.lat_ttfb);

    let report = json!({
        "generated_at": Utc::now().to_rfc3339(),
        "suite_name": records[0].suite_name,
        "summary": {
            "total_runs": summary.total_runs,
            "unique_cases": summary.unique_cases,
            "success_runs": summary.success_runs,
            "failed_runs": summary.failed_runs,
            "success_run_rate": summary.success_rate,
            "avg_score": summary.avg_score,
            "latency_total_ms": total_latency.as_ref().map(|s| json!({"avg": s.avg, "p50": s.p50, "p95": s.p95, "p99": s.p99, "max": s.max})),
            "latency_ttfb_ms": ttfb_latency.as_ref().map(|s| json!({"avg": s.avg, "p50": s.p50, "p95": s.p95, "p99": s.p99, "max": s.max}))
        },
        "case_aggregates": case_aggs.iter().map(|c| {
            json!({
                "case_id": c.case_id,
                "category": c.category,
                "provider": provider_label(c.provider),
                "model": c.model,
                "runs": c.total_runs,
                "success_runs": c.success_runs,
                "failed_runs": c.failed_runs,
                "avg_total_ms": c.avg_total_ms,
                "median_total_ms": c.median_total_ms,
                "avg_ttfb_ms": c.avg_ttfb_ms,
                "median_ttfb_ms": c.median_ttfb_ms,
                "avg_score": c.avg_score,
                "median_score": c.median_score,
                "representative_attempt": c.representative.map(|r| r.attempt),
            })
        }).collect::<Vec<_>>(),
        "records": records
    });

    serde_json::to_string_pretty(&report).context("failed to serialize JSON report")
}

fn build_csv_report(records: &[RunRecord]) -> String {
    let mut csv = String::new();
    csv.push_str("suite_name,case_id,attempt,category,provider,model,request_text,response_text,success,pass,score,latency_ms_total,latency_ms_ttfb,status_code,error_kind,error_message\n");
    for r in records {
        let row = [
            csv_escape(&r.suite_name),
            csv_escape(&r.case_id),
            csv_escape(&r.attempt.to_string()),
            csv_escape(r.category.as_deref().unwrap_or("")),
            csv_escape(provider_label(r.provider)),
            csv_escape(&r.model),
            csv_escape(r.request_text.as_deref().unwrap_or("")),
            csv_escape(r.response_text.as_deref().unwrap_or("")),
            csv_escape(if r.success { "true" } else { "false" }),
            csv_escape(
                &r.pass
                    .map(|v| if v { "true" } else { "false" })
                    .unwrap_or("-"),
            ),
            csv_escape(
                &r.score
                    .map(|v| format!("{v:.3}"))
                    .unwrap_or_else(|| "-".to_string()),
            ),
            csv_escape(&r.latency_ms_total.to_string()),
            csv_escape(&r.latency_ms_ttfb.to_string()),
            csv_escape(
                &r.status_code
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "".to_string()),
            ),
            csv_escape(r.error_kind.as_deref().unwrap_or("")),
            csv_escape(r.error_message.as_deref().unwrap_or("")),
        ];
        csv.push_str(&row.join(","));
        csv.push('\n');
    }
    csv
}

fn percentile_f64(sorted_values: &[f64], p: f64) -> f64 {
    if sorted_values.is_empty() {
        return 0.0;
    }
    let n = sorted_values.len() as f64;
    let rank = (p * (n - 1.0)).clamp(0.0, n - 1.0);
    let lower = rank.floor() as usize;
    let upper = rank.ceil() as usize;
    if lower == upper {
        sorted_values[lower]
    } else {
        let weight = rank - lower as f64;
        sorted_values[lower] + (sorted_values[upper] - sorted_values[lower]) * weight
    }
}

fn opt_u64(v: Option<u64>) -> String {
    v.map(|x| x.to_string())
        .unwrap_or_else(|| "n/a".to_string())
}

fn opt_f64_1(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.1}"))
        .unwrap_or_else(|| "n/a".to_string())
}

fn opt_f64_3(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.3}"))
        .unwrap_or_else(|| "n/a".to_string())
}

fn csv_escape(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') || value.contains('\r') {
        let escaped = value.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        value.to_string()
    }
}

fn provider_label(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Openai => "openai",
        ProviderKind::Lmstudio => "lmstudio",
        ProviderKind::Ollama => "ollama",
        ProviderKind::Gemini => "gemini",
        ProviderKind::Claude => "claude",
    }
}

fn escape_md(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', "<br>")
}

fn md_code_block(s: &str) -> String {
    format!("```text\n{}\n```\n\n", s)
}

fn load_suite(path: &Path) -> Result<SuiteFile> {
    let body = fs::read_to_string(path)
        .with_context(|| format!("failed to read suite file: {}", path.display()))?;
    let parsed = if path.extension().and_then(|x| x.to_str()) == Some("json") {
        serde_json::from_str(&body).context("failed to parse suite json")?
    } else {
        serde_yaml::from_str(&body).context("failed to parse suite yaml")?
    };
    Ok(parsed)
}

fn resolve_provider_config(
    suite: &SuiteFile,
    case: &CaseDef,
    args: &RunArgs,
) -> Result<ProviderConfig> {
    let defaults = suite.suite.defaults.as_ref();
    let provider_from_cli = args.provider.is_some();
    let provider = if let Some(p) = args.provider {
        p
    } else if let Some(p) = case.provider.as_ref() {
        parse_provider(p)?
    } else if let Some(p) = defaults.and_then(|d| d.provider.as_ref()) {
        parse_provider(p)?
    } else {
        ProviderKind::Openai
    };

    let base_url = args
        .base_url
        .clone()
        .unwrap_or_else(|| default_base_url(provider).to_string());
    let defaults_provider = defaults
        .and_then(|d| d.provider.as_deref())
        .and_then(|p| parse_provider(p).ok());
    let use_defaults_for_provider = !provider_from_cli || defaults_provider == Some(provider);

    let endpoint = args
        .endpoint
        .clone()
        .or_else(|| case.endpoint.clone())
        .or_else(|| {
            if use_defaults_for_provider {
                defaults.and_then(|d| d.endpoint.clone())
            } else {
                None
            }
        });
    let model = args
        .model
        .clone()
        .or_else(|| case.model.clone())
        .or_else(|| {
            if use_defaults_for_provider {
                defaults.and_then(|d| d.model.clone())
            } else {
                None
            }
        })
        .unwrap_or_else(|| default_model(provider).to_string());
    let temperature = case
        .temperature
        .or_else(|| defaults.and_then(|d| d.temperature))
        .unwrap_or(0.0);
    let max_tokens = case
        .max_tokens
        .or_else(|| defaults.and_then(|d| d.max_tokens))
        .unwrap_or(512);

    let api_key = read_api_key(provider, args.api_key_env.clone())?;

    Ok(ProviderConfig {
        provider,
        base_url,
        endpoint,
        model,
        api_key,
        temperature,
        max_tokens,
    })
}

fn parse_provider(raw: &str) -> Result<ProviderKind> {
    match raw.to_ascii_lowercase().as_str() {
        "openai" | "openai-compatible" => Ok(ProviderKind::Openai),
        "lmstudio" => Ok(ProviderKind::Lmstudio),
        "ollama" => Ok(ProviderKind::Ollama),
        "gemini" => Ok(ProviderKind::Gemini),
        "claude" => Ok(ProviderKind::Claude),
        _ => bail!("unsupported provider: {raw}"),
    }
}

fn default_base_url(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Openai => "https://api.openai.com",
        ProviderKind::Lmstudio => "http://localhost:1234",
        ProviderKind::Ollama => "http://localhost:11434",
        ProviderKind::Gemini => "https://generativelanguage.googleapis.com",
        ProviderKind::Claude => "https://api.anthropic.com",
    }
}

fn default_model(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Openai => "gpt-4.1-mini",
        ProviderKind::Lmstudio => "local-model",
        ProviderKind::Ollama => "llama3.1:8b",
        ProviderKind::Gemini => "gemini-2.0-flash",
        ProviderKind::Claude => "claude-3-5-sonnet-latest",
    }
}

fn default_api_env(provider: ProviderKind) -> Option<&'static str> {
    match provider {
        ProviderKind::Openai => Some("OPENAI_API_KEY"),
        ProviderKind::Lmstudio => None,
        ProviderKind::Ollama => None,
        ProviderKind::Gemini => Some("GEMINI_API_KEY"),
        ProviderKind::Claude => Some("ANTHROPIC_API_KEY"),
    }
}

fn read_api_key(provider: ProviderKind, custom_env: Option<String>) -> Result<Option<String>> {
    if let Some(env_name) = custom_env {
        return std::env::var(&env_name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(Some)
            .ok_or_else(|| anyhow!("missing API key in env var: {env_name}"));
    }

    match default_api_env(provider) {
        Some(env_name) => std::env::var(env_name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(Some)
            .ok_or_else(|| anyhow!("missing API key in env var: {env_name}")),
        None => Ok(None),
    }
}

async fn call_provider(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    prompt: &str,
    started_at: Instant,
) -> Result<ProviderResponse, ProviderFailure> {
    match cfg.provider {
        ProviderKind::Openai => call_openai(client, cfg, prompt, started_at).await,
        ProviderKind::Lmstudio => call_lmstudio(client, cfg, prompt, started_at).await,
        ProviderKind::Ollama => call_ollama(client, cfg, prompt, started_at).await,
        ProviderKind::Gemini => call_gemini(client, cfg, prompt, started_at).await,
        ProviderKind::Claude => call_claude(client, cfg, prompt, started_at).await,
    }
}

async fn call_openai(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    prompt: &str,
    started_at: Instant,
) -> Result<ProviderResponse, ProviderFailure> {
    let url = join_url(
        &cfg.base_url,
        cfg.endpoint.as_deref().unwrap_or("/v1/responses"),
    );
    let mut headers = default_json_headers();
    set_bearer_auth(&mut headers, cfg.api_key.as_deref())?;
    let body = json!({
        "model": cfg.model,
        "input": prompt,
        "temperature": cfg.temperature,
        "max_output_tokens": cfg.max_tokens
    });
    perform_json_request(
        client,
        url,
        headers,
        body,
        started_at,
        extract_openai_text,
        extract_openai_usage,
    )
    .await
}

async fn call_lmstudio(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    prompt: &str,
    started_at: Instant,
) -> Result<ProviderResponse, ProviderFailure> {
    let url = join_url(
        &cfg.base_url,
        cfg.endpoint.as_deref().unwrap_or("/v1/chat/completions"),
    );
    let mut headers = default_json_headers();
    if let Some(key) = cfg.api_key.as_deref() {
        set_bearer_auth(&mut headers, Some(key))?;
    }
    let body = json!({
        "model": cfg.model,
        "messages": [
            { "role": "user", "content": prompt }
        ],
        "temperature": cfg.temperature,
        "max_tokens": cfg.max_tokens,
        "stream": false
    });
    perform_json_request(
        client,
        url,
        headers,
        body,
        started_at,
        extract_chat_completion_text,
        extract_usage_openai_chat,
    )
    .await
}

async fn call_ollama(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    prompt: &str,
    started_at: Instant,
) -> Result<ProviderResponse, ProviderFailure> {
    let url = join_url(
        &cfg.base_url,
        cfg.endpoint.as_deref().unwrap_or("/api/chat"),
    );
    let headers = default_json_headers();
    let body = json!({
        "model": cfg.model,
        "messages": [
            { "role": "user", "content": prompt }
        ],
        "stream": false,
        "options": {
            "temperature": cfg.temperature
        }
    });

    perform_json_request(
        client,
        url,
        headers,
        body,
        started_at,
        extract_ollama_text,
        extract_ollama_usage,
    )
    .await
}

async fn call_gemini(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    prompt: &str,
    started_at: Instant,
) -> Result<ProviderResponse, ProviderFailure> {
    let path = format!("/v1beta/models/{}:generateContent", cfg.model);
    let url = join_url(
        &cfg.base_url,
        cfg.endpoint.as_deref().unwrap_or(path.as_str()),
    );

    let mut headers = default_json_headers();
    let key = cfg.api_key.as_ref().ok_or_else(|| ProviderFailure {
        status_code: None,
        kind: "auth_error".to_string(),
        message: "missing API key".to_string(),
        latency_ms_ttfb: None,
        latency_ms_total: started_at.elapsed().as_millis() as u64,
    })?;
    headers.insert(
        "x-goog-api-key",
        HeaderValue::from_str(key).map_err(|e| ProviderFailure {
            status_code: None,
            kind: "request_error".to_string(),
            message: format!("invalid x-goog-api-key header: {e}"),
            latency_ms_ttfb: None,
            latency_ms_total: started_at.elapsed().as_millis() as u64,
        })?,
    );

    let body = json!({
        "contents": [
            {
                "parts": [
                    { "text": prompt }
                ]
            }
        ],
        "generationConfig": {
            "temperature": cfg.temperature,
            "maxOutputTokens": cfg.max_tokens
        }
    });

    perform_json_request(
        client,
        url,
        headers,
        body,
        started_at,
        extract_gemini_text,
        extract_gemini_usage,
    )
    .await
}

async fn call_claude(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    prompt: &str,
    started_at: Instant,
) -> Result<ProviderResponse, ProviderFailure> {
    let url = join_url(
        &cfg.base_url,
        cfg.endpoint.as_deref().unwrap_or("/v1/messages"),
    );
    let mut headers = default_json_headers();

    let key = cfg.api_key.as_ref().ok_or_else(|| ProviderFailure {
        status_code: None,
        kind: "auth_error".to_string(),
        message: "missing API key".to_string(),
        latency_ms_ttfb: None,
        latency_ms_total: started_at.elapsed().as_millis() as u64,
    })?;
    headers.insert(
        "x-api-key",
        HeaderValue::from_str(key).map_err(|e| ProviderFailure {
            status_code: None,
            kind: "request_error".to_string(),
            message: format!("invalid x-api-key header: {e}"),
            latency_ms_ttfb: None,
            latency_ms_total: started_at.elapsed().as_millis() as u64,
        })?,
    );
    headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));

    let body = json!({
        "model": cfg.model,
        "max_tokens": cfg.max_tokens,
        "temperature": cfg.temperature,
        "messages": [
            { "role": "user", "content": prompt }
        ]
    });

    perform_json_request(
        client,
        url,
        headers,
        body,
        started_at,
        extract_claude_text,
        extract_claude_usage,
    )
    .await
}

fn default_json_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers
}

fn set_bearer_auth(headers: &mut HeaderMap, api_key: Option<&str>) -> Result<(), ProviderFailure> {
    let key = api_key.ok_or_else(|| ProviderFailure {
        status_code: None,
        kind: "auth_error".to_string(),
        message: "missing API key".to_string(),
        latency_ms_ttfb: None,
        latency_ms_total: 0,
    })?;
    let value = format!("Bearer {key}");
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&value).map_err(|e| ProviderFailure {
            status_code: None,
            kind: "request_error".to_string(),
            message: format!("invalid authorization header: {e}"),
            latency_ms_ttfb: None,
            latency_ms_total: 0,
        })?,
    );
    Ok(())
}

async fn perform_json_request(
    client: &reqwest::Client,
    url: String,
    headers: HeaderMap,
    body: Value,
    started_at: Instant,
    text_extractor: fn(&Value) -> Option<String>,
    usage_extractor: fn(&Value) -> (Option<u64>, Option<u64>, Option<u64>),
) -> Result<ProviderResponse, ProviderFailure> {
    let response = client
        .post(&url)
        .headers(headers)
        .json(&body)
        .send()
        .await
        .map_err(|e| map_request_error(e, started_at.elapsed().as_millis() as u64))?;

    let latency_ms_ttfb = started_at.elapsed().as_millis() as u64;
    let status = response.status();
    let status_code = status.as_u16();

    let bytes = response.bytes().await.map_err(|e| ProviderFailure {
        status_code: Some(status_code),
        kind: "response_read_error".to_string(),
        message: e.to_string(),
        latency_ms_ttfb: Some(latency_ms_ttfb),
        latency_ms_total: started_at.elapsed().as_millis() as u64,
    })?;
    let latency_ms_total = started_at.elapsed().as_millis() as u64;

    if !status.is_success() {
        let body_text = String::from_utf8_lossy(&bytes).to_string();
        let kind = if status.is_client_error() {
            "http_4xx"
        } else if status.is_server_error() {
            "http_5xx"
        } else {
            "http_error"
        };
        return Err(ProviderFailure {
            status_code: Some(status_code),
            kind: kind.to_string(),
            message: body_text,
            latency_ms_ttfb: Some(latency_ms_ttfb),
            latency_ms_total,
        });
    }

    let response_json: Value = serde_json::from_slice(&bytes).map_err(|e| ProviderFailure {
        status_code: Some(status_code),
        kind: "parse_error".to_string(),
        message: e.to_string(),
        latency_ms_ttfb: Some(latency_ms_ttfb),
        latency_ms_total,
    })?;
    let response_text = text_extractor(&response_json).ok_or_else(|| ProviderFailure {
        status_code: Some(status_code),
        kind: "parse_error".to_string(),
        message: "could not extract response text from JSON".to_string(),
        latency_ms_ttfb: Some(latency_ms_ttfb),
        latency_ms_total,
    })?;
    let (input_tokens, output_tokens, total_tokens) = usage_extractor(&response_json);

    Ok(ProviderResponse {
        status_code,
        response_text,
        response_json,
        input_tokens,
        output_tokens,
        total_tokens,
        latency_ms_ttfb,
        latency_ms_total,
    })
}

fn map_request_error(err: reqwest::Error, elapsed_ms: u64) -> ProviderFailure {
    let kind = if err.is_timeout() {
        "timeout"
    } else if err.is_connect() {
        "connect_error"
    } else {
        "request_error"
    };
    ProviderFailure {
        status_code: None,
        kind: kind.to_string(),
        message: err.to_string(),
        latency_ms_ttfb: None,
        latency_ms_total: elapsed_ms,
    }
}

fn extract_openai_text(v: &Value) -> Option<String> {
    if let Some(s) = v.get("output_text").and_then(Value::as_str) {
        return Some(s.to_string());
    }

    if let Some(arr) = v.get("output").and_then(Value::as_array) {
        let mut chunks = Vec::new();
        for item in arr {
            if let Some(contents) = item.get("content").and_then(Value::as_array) {
                for c in contents {
                    if let Some(text) = c.get("text").and_then(Value::as_str) {
                        chunks.push(text.to_string());
                    }
                }
            }
        }
        if !chunks.is_empty() {
            return Some(chunks.join("\n"));
        }
    }
    extract_chat_completion_text(v)
}

fn extract_chat_completion_text(v: &Value) -> Option<String> {
    v.get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|msg| msg.get("content"))
        .and_then(Value::as_str)
        .map(|s| s.to_string())
}

fn extract_ollama_text(v: &Value) -> Option<String> {
    v.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .map(|s| s.to_string())
}

fn extract_gemini_text(v: &Value) -> Option<String> {
    let candidates = v.get("candidates")?.as_array()?;
    let first = candidates.first()?;
    let parts = first
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)?;
    let mut chunks = Vec::new();
    for p in parts {
        if let Some(text) = p.get("text").and_then(Value::as_str) {
            chunks.push(text.to_string());
        }
    }
    if chunks.is_empty() {
        None
    } else {
        Some(chunks.join("\n"))
    }
}

fn extract_claude_text(v: &Value) -> Option<String> {
    let content = v.get("content")?.as_array()?;
    let mut chunks = Vec::new();
    for block in content {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                chunks.push(text.to_string());
            }
        }
    }
    if chunks.is_empty() {
        None
    } else {
        Some(chunks.join("\n"))
    }
}

fn extract_openai_usage(v: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
    (
        v.get("usage")
            .and_then(|u| u.get("input_tokens"))
            .and_then(Value::as_u64),
        v.get("usage")
            .and_then(|u| u.get("output_tokens"))
            .and_then(Value::as_u64),
        v.get("usage")
            .and_then(|u| u.get("total_tokens"))
            .and_then(Value::as_u64),
    )
}

fn extract_usage_openai_chat(v: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
    (
        v.get("usage")
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(Value::as_u64),
        v.get("usage")
            .and_then(|u| u.get("completion_tokens"))
            .and_then(Value::as_u64),
        v.get("usage")
            .and_then(|u| u.get("total_tokens"))
            .and_then(Value::as_u64),
    )
}

fn extract_ollama_usage(v: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
    let input = v.get("prompt_eval_count").and_then(Value::as_u64);
    let output = v.get("eval_count").and_then(Value::as_u64);
    let total = match (input, output) {
        (Some(i), Some(o)) => Some(i + o),
        _ => None,
    };
    (input, output, total)
}

fn extract_gemini_usage(v: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
    let input = v
        .get("usageMetadata")
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(Value::as_u64);
    let output = v
        .get("usageMetadata")
        .and_then(|u| u.get("candidatesTokenCount"))
        .and_then(Value::as_u64);
    let total = v
        .get("usageMetadata")
        .and_then(|u| u.get("totalTokenCount"))
        .and_then(Value::as_u64)
        .or_else(|| match (input, output) {
            (Some(i), Some(o)) => Some(i + o),
            _ => None,
        });
    (input, output, total)
}

fn extract_claude_usage(v: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
    let input = v
        .get("usage")
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_u64);
    let output = v
        .get("usage")
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64);
    let total = match (input, output) {
        (Some(i), Some(o)) => Some(i + o),
        _ => None,
    };
    (input, output, total)
}

fn evaluate_assertion(case: &CaseDef, response_text: &str) -> Result<Option<EvalResult>> {
    let Some(assertion) = case.assertion.as_ref() else {
        return Ok(None);
    };

    let pass = match assertion.kind.as_str() {
        "exact_match" => {
            let expected = case
                .expected
                .as_ref()
                .ok_or_else(|| anyhow!("case {}: exact_match requires expected", case.id))?;
            response_text.trim() == expected.trim()
        }
        "contains" => {
            let expected = case
                .expected
                .as_ref()
                .ok_or_else(|| anyhow!("case {}: contains requires expected", case.id))?;
            response_text.contains(expected)
        }
        "regex" => {
            let pattern = assertion
                .pattern
                .as_ref()
                .or(case.expected.as_ref())
                .ok_or_else(|| anyhow!("case {}: regex requires pattern or expected", case.id))?;
            let re =
                Regex::new(pattern).with_context(|| format!("case {}: invalid regex", case.id))?;
            re.is_match(response_text)
                .with_context(|| format!("case {}: regex execution failed", case.id))?
        }
        "json_field_match" => {
            let field = assertion
                .field
                .as_ref()
                .ok_or_else(|| anyhow!("case {}: json_field_match requires field", case.id))?;
            let expected = assertion
                .value
                .as_ref()
                .or(case.expected.as_ref())
                .ok_or_else(|| {
                    anyhow!(
                        "case {}: json_field_match requires value or expected",
                        case.id
                    )
                })?;
            let parsed: Value = serde_json::from_str(response_text)
                .with_context(|| format!("case {}: response is not valid JSON", case.id))?;
            let actual = get_json_path_value(&parsed, field)
                .ok_or_else(|| anyhow!("case {}: JSON field not found: {}", case.id, field))?;
            json_value_to_string(actual) == expected.trim()
        }
        other => bail!("case {}: unsupported assertion type: {}", case.id, other),
    };

    Ok(Some(EvalResult {
        pass,
        score: if pass { 1.0 } else { 0.0 },
    }))
}

fn get_json_path_value<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cursor = value;
    for segment in path.split('.') {
        cursor = cursor.get(segment)?;
    }
    Some(cursor)
}

fn json_value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        _ => v.to_string(),
    }
}

fn write_jsonl(out_dir: &Path, suite_name: &str, records: &[RunRecord]) -> Result<PathBuf> {
    let ts = Utc::now().format("%Y%m%dT%H%M%SZ");
    let filename = format!("results_{}_{}.jsonl", sanitize_name(suite_name), ts);
    let path = out_dir.join(filename);
    let mut output = String::new();
    for record in records {
        output.push_str(&serde_json::to_string(record)?);
        output.push('\n');
    }
    fs::write(&path, output).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(path)
}

fn sanitize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    out
}

fn print_case_response(case: &CaseDef, attempt: u32, response_text: &str, max_chars: usize) {
    let shown = truncate_chars(response_text, max_chars);
    println!("---");
    println!("case: {} (attempt {attempt})", case.id);
    println!("response: {}", shown);
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let truncated: String = s.chars().take(max_chars).collect();
    format!("{truncated}...")
}

fn join_url(base: &str, path: &str) -> String {
    let left = base.trim_end_matches('/');
    let right = path.trim_start_matches('/');
    format!("{left}/{right}")
}

fn print_summary(records: &[RunRecord], output_file: &Path) {
    let summary = summarize(records);

    println!("results: {}", output_file.display());
    println!(
        "cases: {} | total_runs: {}",
        summary.unique_cases, summary.total_runs
    );
    println!(
        "runs: success={} failed={}",
        summary.success_runs, summary.failed_runs
    );
    println!("success_run_rate: {:.2}%", summary.success_rate * 100.0);
    if let Some(score) = summary.avg_score {
        println!("avg_score: {:.3}", score);
    }
    print_latency("latency_total_ms", &summary.lat_total);
    print_latency("latency_ttfb_ms", &summary.lat_ttfb);
}

fn print_latency(label: &str, values: &[u64]) {
    if values.is_empty() {
        println!("{label}: n/a");
        return;
    }
    let avg = values.iter().sum::<u64>() as f64 / values.len() as f64;
    let p50 = percentile(values, 0.50);
    let p95 = percentile(values, 0.95);
    let p99 = percentile(values, 0.99);
    let max = *values.last().unwrap_or(&0);
    println!(
        "{label}: avg={:.1} p50={} p95={} p99={} max={}",
        avg, p50, p95, p99, max
    );
}

fn percentile(sorted_values: &[u64], p: f64) -> u64 {
    if sorted_values.is_empty() {
        return 0;
    }
    let n = sorted_values.len() as f64;
    let rank = (p * (n - 1.0)).clamp(0.0, n - 1.0);
    let lower = rank.floor() as usize;
    let upper = rank.ceil() as usize;
    match lower.cmp(&upper) {
        Ordering::Equal => sorted_values[lower],
        Ordering::Less => {
            let weight = rank - lower as f64;
            let a = sorted_values[lower] as f64;
            let b = sorted_values[upper] as f64;
            (a + (b - a) * weight).round() as u64
        }
        Ordering::Greater => sorted_values[lower],
    }
}
