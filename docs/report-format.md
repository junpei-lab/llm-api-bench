# レポート生成運用ガイド（安定運用）

## 1. 目的
毎回同じ手順・同じ体裁でベンチマークレポートを生成するための運用ルールを定義する。

## 2. 対象コマンド
- 実行: `llm-api-bench run --suite <path> ...`
- レポート生成: `llm-api-bench report --input <results.jsonl> --format md --output <path>`

## 3. 標準フロー（SOP）
1. ベンチマーク実行
2. 生成されたJSONLを入力としてMarkdownレポート生成
3. レポートの必須セクションを確認

既定実行回数:
- `run` は1ケースあたり `10` 試行（`--runs-per-case`）を実施する

## 4. 推奨実行例
```bash
# 例: LM Studio
cargo run -- run \
  --suite fixtures/suite_ja_basic.yaml \
  --provider lmstudio \
  --model lfm2.5-1.2b-jp \
  --out-dir artifacts

# 最新JSONLからMarkdownレポートを固定ファイル名で出力
latest_jsonl="$(ls -1t artifacts/results_*.jsonl | head -n 1)"
cargo run -- report \
  --input "$latest_jsonl" \
  --format md \
  --output artifacts/latest.report.md
```

## 5. Markdownレポート固定フォーマット（v1）
以下の順序・見出しを固定とする。

1. `# LLM API Bench Report`
2. メタ情報（Generated At / Suite / Providers / Models）
3. `## Summary`（2列テーブル）
4. `## Latency`（`avg/p50/p95/p99/max` を含む6列テーブル）
5. `## Case Results`（ケース単位の一覧テーブル）
6. `## Request / Response`（ケースごとのリクエスト/レスポンス本文）

補足:
- `Case Results` はケース単位で `avg_*` と `median_*` を表示する
- `Request / Response` は各ケースの全試行から、`latency_ms_total` の中央値に最も近い1試行のみ表示する

## 6. 必須確認項目
- `Summary` に `total_cases`, `success`, `failed`, `success_rate` がある
- `Latency` に `latency_total_ms`, `latency_ttfb_ms` がある
- `Case Results` に全ケースが出ている
- `Request / Response` に各ケースの `Request` と `Response` がある

## 7. 注意点
- 古いJSONL（`request_text` 追加前の実行結果）では `Request` が `not recorded in this run` になる
- 再現可能な比較のため、比較対象レポートは同じ `suite` と `model` 条件で生成する
- `--concurrency`, `--max-retries` は現時点でプレースホルダ（挙動変更なし）
