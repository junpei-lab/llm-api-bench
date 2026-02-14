# llm-api-bench

LLM APIのベンチマークを行うRust製CLIです。  
Suite（YAML/JSON）で定義した複数プロンプトを実行し、以下を記録します。

- レスポンス時間（TTFB / Total）
- 応答本文
- 精度判定（`exact_match` / `contains` / `regex` / `json_field_match`）
- APIエラー情報

対応プロバイダ:

- OpenAI
- LM Studio
- Ollama
- Gemini
- Claude

## インストール / ビルド

```bash
cargo build
```

CLIヘルプ:

```bash
cargo run -- --help
cargo run -- run --help
```

## Usage

基本実行:

```bash
cargo run -- run --suite fixtures/suite_ja_basic.yaml --provider openai --print-response
```

主なオプション:

- `--suite <PATH>`: ベンチマーク定義ファイル（必須）
- `--provider <openai|lmstudio|ollama|gemini|claude>`
- `--base-url <URL>`: APIベースURL上書き
- `--endpoint <PATH>`: エンドポイント上書き
- `--model <MODEL>`
- `--api-key-env <ENV_NAME>`: APIキー環境変数名上書き
- `--timeout-ms <N>`: タイムアウト（既定: `30000`）
- `--runs-per-case <N>`: 1ケースあたりの実行回数（既定: `10`）
- `--out-dir <DIR>`: 結果出力先（既定: `artifacts`）
- `--print-response`: 各ケースの応答を標準出力に表示
- `--response-max-chars <N>`: 表示最大文字数（既定: `200`）

レポート生成（既存JSONLから）:

```bash
cargo run -- report --input artifacts/results_ja-core-ability-3cases_20260214T091834Z.jsonl --format md
```

安定運用（毎回同じ体裁で生成）:

```bash
latest_jsonl="$(ls -1t artifacts/results_*.jsonl | head -n 1)"
cargo run -- report --input "$latest_jsonl" --format md --output artifacts/latest.report.md
```

`report` オプション:

- `--input <PATH>`: 入力JSONL（必須）
- `--format <md|json|csv>`: 出力形式（既定: `md`）
- `--output <PATH>`: 出力先（省略時は入力ファイルと同ディレクトリに自動命名）

## プロバイダ別実行例

```bash
# OpenAI
OPENAI_API_KEY=... cargo run -- run --suite fixtures/suite_ja_basic.yaml --provider openai --print-response

# LM Studio (local server)
cargo run -- run --suite fixtures/suite_ja_basic.yaml --provider lmstudio --model <local-model-name> --print-response

# Ollama (local)
cargo run -- run --suite fixtures/suite_ja_basic.yaml --provider ollama --model llama3.1:8b --print-response

# Gemini
GEMINI_API_KEY=... cargo run -- run --suite fixtures/suite_ja_basic.yaml --provider gemini --model gemini-2.0-flash --print-response

# Claude
ANTHROPIC_API_KEY=... cargo run -- run --suite fixtures/suite_ja_basic.yaml --provider claude --model claude-3-5-sonnet-latest --print-response
```

## Suiteフォーマット（例）

```yaml
suite:
  name: ja-core-ability-3cases
  defaults:
    provider: openai
    endpoint: /v1/responses
    model: gpt-4.1-mini
    temperature: 0
    max_tokens: 512
cases:
  - id: sample-001
    prompt: "日本の首都を答えてください。"
    expected: "東京"
    assertion:
      type: exact_match
```

実サンプルは `fixtures/suite_ja_basic.yaml` を参照してください。

## 出力

実行後、`--out-dir` 配下にJSONLが出力されます。

- ファイル例: `artifacts/results_ja-core-ability-3cases_YYYYMMDDTHHMMSSZ.jsonl`
- 1行1レコード（= 1試行）で、`attempt`, `latency_ms_total`, `latency_ms_ttfb`, `response_text`, `score` などを保持
- 既定では1ケース10試行なので、3ケースなら30レコード出力される

## 現在の実装状況

- 実装済み: `run --suite`
- 実装済み: `report --input --format <md|json|csv>`
- 未実装（仕様のみ）: `compare`
- `--concurrency`, `--max-retries` は現状プレースホルダです（警告表示のみ）

レポート仕様（重要）:
- `Case Results` はケース単位の集計（`avg_*`, `median_*`）を表示
- `Request / Response` は各ケースの全試行から、`latency_ms_total` の中央値に最も近い1試行のみ表示

## 仕様

詳細仕様は `docs/spec.md` を参照してください。

レポート固定フォーマットと運用手順は `docs/report-format.md` を参照してください。
