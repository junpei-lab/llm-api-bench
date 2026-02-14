# LLM API Bench CLI 仕様書

## 1. 目的
本アプリケーションは、LLMをAPI経由で呼び出した際の以下を計測・比較・レポートするRust製CLIツールである。

- リクエスト情報（モデル、パラメータ、入力サイズなど）
- レスポンス時間（TTFB、総応答時間、スループット）
- レスポンス精度（期待値との一致度）

## 2. スコープ
### 2.1 対象
- HTTPベースのLLM API
  - OpenAI
  - LM Studio
  - Ollama
  - Gemini
  - Claude
- 単発実行およびバッチ実行
- JSON / Markdown / CSVによる結果出力

### 2.2 非対象（初版）
- GUI
- 分散実行
- 学習・再学習

## 3. 用語
- **Case**: 1つのベンチマーク入力（プロンプト、期待値、メタ情報）  
- **Run**: Caseを1回実行した結果  
- **Suite**: 複数Caseの集合  
- **TTFB**: Time To First Byte（最初のレスポンス受信までの時間）  
- **Accuracy Score**: 期待値との一致を0.0〜1.0で数値化した値  

## 4. ユースケース
1. 開発者がモデル変更時の性能・精度差分を確認する
2. APIパラメータ（temperature等）変更による品質影響を評価する
3. CIで回帰検知を行う

## 5. 機能要件
### 5.1 入力
- ベンチマーク定義ファイル（YAML or JSON）
- API接続情報（環境変数またはCLI引数）
- 実行パラメータ（並列数、リトライ回数、タイムアウト等）

### 5.2 実行
- 単一Case実行
- Suite実行
- 複数モデル比較実行
- ウォームアップ実行（オプション）
- リトライ（指数バックオフ）
- 1Caseあたり複数回実行（既定10回）し、試行ごとの結果を記録
- プロバイダ別アダプタによる共通実行
  - 入力正規化（prompt / model / temperature / max_tokens）
  - 出力正規化（response_text / status / usage）

### 5.3 計測
- request_start_at / first_byte_at / response_end_at（UTC ISO8601）
- latency_ms_total
- latency_ms_ttfb
- output_tokens_per_sec（トークン情報取得可能な場合）
- HTTPステータス、エラー分類（timeout, 4xx, 5xx, parse_error）

### 5.4 精度評価
初版では以下の評価方式をサポートする。

- **exact_match**: 完全一致（前後空白除去後）
- **contains**: 期待文字列を含むか
- **regex**: 正規表現一致
- **json_field_match**: JSONレスポンスの指定キー一致

各Caseに `assertion` を定義し、pass/failおよびscoreを算出する。

### 5.5 出力
- 実行ごとの生データ（JSON Lines）
- 1試行ごとに `attempt` を記録
- 集計レポート（JSON / Markdown / CSV）
- ケースごとのレスポンス本文（`response_text`。`--mask-sensitive` 指定時はマスク）
- サマリー指標
  - 実行件数、成功率、失敗率
  - latency_ms_total の avg/p50/p95/p99/max
  - latency_ms_ttfb の avg/p50/p95/p99/max
  - accuracy score の avg

## 6. CLI仕様（初版）
### 6.1 コマンド
- `llm-api-bench run --case <path>`
- `llm-api-bench run --suite <path>`
- `llm-api-bench compare --suite <path> --model <name> --model <name>`
- `llm-api-bench report --input <results.jsonl> --format <json|md|csv>`

### 6.2 共通オプション
- `--provider <name>`（`openai|lmstudio|ollama|gemini|claude`）
- `--base-url <url>`
- `--endpoint <path>`（プロバイダ既定エンドポイントを上書き）
- `--api-key-env <ENV_NAME>`（プロバイダ既定を上書き）
- `--timeout-ms <ms>`（既定: 30000）
- `--max-retries <n>`（既定: 2）
- `--concurrency <n>`（既定: 1）
- `--runs-per-case <n>`（既定: 10）
- `--out-dir <dir>`（既定: `./artifacts`）
- `--seed <u64>`（再現性が必要な場合）
- `--print-response`（各Caseのレスポンス本文を標準出力に表示）
- `--response-max-chars <n>`（標準出力に表示するレスポンス最大文字数。既定: 200）

### 6.3 プロバイダ既定値
| provider | default base URL | default endpoint | auth |
| --- | --- | --- | --- |
| openai | `https://api.openai.com` | `/v1/responses` | Bearer (`OPENAI_API_KEY`) |
| lmstudio | `http://localhost:1234` | `/v1/chat/completions` | 任意（ローカル用途想定） |
| ollama | `http://localhost:11434` | `/api/chat` | 不要 |
| gemini | `https://generativelanguage.googleapis.com` | `/v1beta/models/{model}:generateContent` | `x-goog-api-key` (`GEMINI_API_KEY`) |
| claude | `https://api.anthropic.com` | `/v1/messages` | `x-api-key` (`ANTHROPIC_API_KEY`) |

補足:
- `--base-url` 指定時は既定値を上書きする。
- Suite定義の `defaults.endpoint` でエンドポイントを個別調整できる。

### 6.4 実行例（プロバイダ別）
```bash
# OpenAI
OPENAI_API_KEY=... llm-api-bench run --suite fixtures/suite_ja_basic.yaml --provider openai --print-response

# LM Studio (local)
llm-api-bench run --suite fixtures/suite_ja_basic.yaml --provider lmstudio --model <local-model-name> --print-response

# Ollama (local)
llm-api-bench run --suite fixtures/suite_ja_basic.yaml --provider ollama --model llama3.1:8b --print-response

# Gemini
GEMINI_API_KEY=... llm-api-bench run --suite fixtures/suite_ja_basic.yaml --provider gemini --model gemini-2.0-flash --print-response

# Claude
ANTHROPIC_API_KEY=... llm-api-bench run --suite fixtures/suite_ja_basic.yaml --provider claude --model claude-3-5-sonnet-latest --print-response
```

## 7. ベンチマーク定義フォーマット
```yaml
suite:
  name: basic-qa
  description: baseline suite
  defaults:
    provider: openai
    endpoint: /v1/responses
    model: gpt-4.1-mini
    temperature: 0
    max_tokens: 256
cases:
  - id: qa-001
    prompt: "日本の首都は？"
    expected: "東京"
    assertion:
      type: exact_match
  - id: qa-002
    prompt: "2+2は？"
    expected: "4"
    assertion:
      type: regex
      pattern: ".*4.*"
```

## 8. レポート形式
### 8.1 JSON
- 機械可読の完全データ

### 8.2 Markdown
- 人間向けの概要
- 表形式でモデル比較
- 固定セクション順（v1）
  - `LLM API Bench Report`
  - `Summary`
  - `Latency`
  - `Case Results`
  - `Request / Response`
- `Case Results` はケース単位で平均値・中央値を含む集計を表示する
- `Request / Response` は各Caseについて、`latency_ms_total` の中央値に最も近い1試行のみ掲載する

### 8.3 CSV
- BI/スプレッドシート連携向け

### 8.4 安定運用ルール
- レポート生成時は `--output` を明示し、成果物パスを固定できること
- 運用手順と確認項目は `docs/report-format.md` に従うこと

## 9. 非機能要件
- Rust stableでビルド可能
- 1,000件規模のCaseでメモリ使用量が過度に増加しないこと
- ネットワークエラー時に部分結果を保存すること
- ログレベル切替（error/warn/info/debug）

## 10. セキュリティ要件
- APIキーをログ出力しない
- 機微情報を含む可能性があるprompt/responseのマスキングオプションを提供
- TLS検証を無効化しない（明示オプションがない限り）

## 11. 受け入れ条件（MVP）
- `run --suite` が実行でき、JSON Linesに結果を書き出せる
- `report` でMarkdownサマリーを生成できる
- 4種の精度評価（exact_match / contains / regex / json_field_match）が動作する
- p50/p95/p99を含む遅延指標を出力できる
- APIエラー時に終了コードが非0になる
- `fixtures/suite_ja_basic.yaml` の3ケース実行時に、各レスポンスを `--print-response` で確認できる
- 以下プロバイダで `run --suite` が動作する
  - `openai`
  - `lmstudio`
  - `ollama`
  - `gemini`
  - `claude`

## 12. 今後の拡張
- ストリーミング応答の詳細計測
- semantic similarityベースの精度評価
- プロバイダプラグイン機構
- GitHub Actionsテンプレート提供

## 13. 日本語ベンチマーク（初期3ケース）
初期状態で、実行確認に使う日本語スイートを `fixtures/suite_ja_basic.yaml` として提供する。

### 13.1 目的
- 日本語入力に対する中核能力（制約処理、曖昧性解消、知識統合）を短時間で確認する
- 応答時間と精度を同時に確認する

### 13.2 ケース設計
1. **論理推論・制約処理**
2. **言語理解・曖昧性解消**
3. **知識統合・創造的再構成**

### 13.3 各ケースで測る能力
| プロンプト | 測れる能力 |
| --- | --- |
| 論理推論・制約処理 | 論理・注意力・長期保持 |
| 言語理解・曖昧性解消 | 言語理解・説明力 |
| 知識統合・創造的再構成 | 知識統合・表現力 |

### 13.4 実行例
```bash
llm-api-bench run --suite fixtures/suite_ja_basic.yaml --print-response --out-dir artifacts
```

上記実行時、3ケースそれぞれのレスポンスを標準出力で確認でき、詳細は `artifacts/*.jsonl` に保存される。
