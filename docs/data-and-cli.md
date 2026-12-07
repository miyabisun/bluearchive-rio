# 保存データ・CLI・MCP連携

Rio がローカルに保存するファイル・データベースの構造と、コマンドラインおよび MCP（Model Context Protocol）サーバーの仕様を説明します。

## 保存先と関連ファイル

既定の保存先フォルダは `%APPDATA%\io.github.miyabisun.bluearchive-rio` です。環境変数 `RIO_DATA_DIR` にフォルダパスを指定して起動すると、既存のデータを触らずに指定フォルダへデータベースと設定を作ります。

| ファイル | 役割 |
| --- | --- |
| `rio.db` | 戦闘履歴・プレイヤー・手動登録・参考シート・順位リスト・推理メモを収める SQLite データベース |
| `settings.json` | テーマ、ウィンドウの位置と大きさ、参考スプレッドシートの URL・外部辞書 CSV パス・偏り設定 |
| `aliases.csv` | 設定画面の「独自の略称を追加」で登録した略称辞書（`正式名,略称` の UTF-8 CSV。未登録時は作成しない） |
| `list-trail.log` | 履歴一覧の行追跡と候補算出の診断ログ（番号のみ記録しプレイヤー名は含まない。512 KiB でローテーション） |
| `ドキュメント\Aoi\aoi.yaml` | 姉妹アプリ Aoi が書き出す所持生徒データ（読み取り専用で参照） |

## SQLite のテーブル構成

`rio.db` で生徒の枠を表す 12 列は、攻撃側が `a1`〜`a4`・`asp1`・`asp2`、防衛側が `d1`〜`d4`・`dsp1`・`dsp2` で、すべて SchaleDB の生徒 ID（整数）を格納します。スペシャル 2 人は左右を区別しないため、ID の小さい方を `asp1`・`dsp1` に正規化して保存します。

| テーブル | 主な列と内容 |
| --- | --- |
| `players` | `id`、名前プレート画像 `plate`（PNG BLOB）、手動設定名 `name`、プロフィールアイコン `icon`（名前付きのみ、80×80 PNG） |
| `battles` | `seen_at`、`attacker`・`defender`（匿名は NULL）、`attacker_won`、生徒 12 列、重複防止用の指紋 `fingerprint`、`user_attacked` |
| `list_rows` | 対戦履歴一覧の 1 行。直上の行 `above`、`attacked`、`won`、`opponent`、時刻範囲 `earliest`・`latest`（Unix 秒）、紐付いた `battle` |
| `barred` | 「編成NG」に設定した生徒 ID（`student`） |
| `tiers` | Tier 表の割り当て。`student` と `tier`（S=0, A=1, B=2, C=3, D=4） |
| `registered` | 手動登録した攻防ペア。`added_at`、生徒 12 列、紹介戦績 `reported_battles`・`reported_wins`、参照先 `url` |
| `sheet_battles` | スプレッドシートから取り込んだ参考データ。`source_url`、`attacker_won`、生徒 12 列、`video_url`、`note`、`version`、`stats`（統計=TRUE なら 1）、`fingerprint` |
| `sheet_sync` | スプレッドシートの最終同期結果（1 行固定。更新日時・総数・新規・重複・スキップ・未解決表記一覧） |
| `ranking_sessions` | 順位リストの観測セッション（`id`、`observed_at`、`observed_at_epoch`） |
| `ranking_entries` | セッションごとの 1〜100 位の記録（`rank`、`player`、`d1`・`sp1`・`sp2` とそれぞれの `*_star`・`*_weapon`） |
| `deduction_notes` | 匿名戦闘や順位行・プレイヤーに付けた自由メモ（`target_key`、`note`、`updated_at`） |
| `tentative_links` | 匿名対象から既知プレイヤーへの仮紐付け（`target_key`、`player_id`、`updated_at`） |

戦闘の重複判定に使う `fingerprint` は詳細画面に表示される 12 人の与ダメージ数値を `a1` から `dsp2` の順に `-` で連結した文字列です。ダメージ値はこの重複排除にのみ使用します。

`sqlite3` などのツールから直接クエリを実行して集計することもできます。

```sh
sqlite3 "%APPDATA%\io.github.miyabisun.bluearchive-rio\rio.db" "SELECT seen_at, attacker_won, d1, d2, d3, d4, dsp1, dsp2 FROM battles WHERE defender = 2"
```

## コマンドライン引数

実行ファイルに引数を付けて起動すると、ウィンドウを開かずに標準出力へ結果を出します（下表はファイル名を `bluearchive-rio.exe` にした場合の例です）。

| コマンド | 動作 |
| --- | --- |
| `bluearchive-rio read <png>...` | スクリーンショット画像から戦闘履歴を読み取って登録する |
| `bluearchive-rio predict <png>...` | 対戦相手画面のスクリーンショットから防衛候補と攻撃候補を表示する |
| `bluearchive-rio list` | 登録済みの戦闘履歴を新しい順に表示する |
| `bluearchive-rio name <プレイヤー番号> <名前>` | 指定番号のプレイヤーに表示名を付ける |
| `bluearchive-rio roster` | Aoi から読み取った手持ち生徒の一覧を表示する |
| `bluearchive-rio mcp` | 標準入出力（stdio）の MCP サーバーとして起動する |

`list` の出力例は次のとおりです（先頭の日時は Rio がその戦闘を登録した日時です）。

```text
#1 2026-11-17 03:19:17 攻撃側の勝ち
  攻撃 プレイヤー#1: A1 ホシノ / A2 マリナ / A3 ヒビキ（応援団） / A4 ハスミ（水着） | SP イロハ / SP ミチル（ドレス）
  防衛 プレイヤー#2: D1 アツコ / D2 マリナ / D3 トキ / D4 イオリ | SP イロハ / SP ミチル（ドレス）
```

## MCP サーバー連携

Rio は 2 つの形態で MCP（JSON-RPC 2.0）を提供します。

### 1. 標準入出力の MCP サーバー

`bluearchive-rio mcp` で起動すると、ウィンドウを開かずに編成登録データを操作できます。GUI アプリと同じデータベースを安全に共有し、同時起動にも対応しています（MCP 側で行った変更は、GUI で「編集」タブを開き直すか次に対戦相手を読み取った時点で画面に反映されます）。

```json
{
  "mcpServers": {
    "rio": {
      "command": "C:\\Tools\\bluearchive-rio.exe",
      "args": ["mcp"]
    }
  }
}
```

| ツール | 動作 |
| --- | --- |
| `find_students` | 生徒を名前の一部（ひらがな・カタカナ可）で検索し、名前と SchaleDB ID を返す |
| `list_formations` | 手動登録した編成を新しい順にすべて返す |
| `register_formation` | 攻撃（`attack`）と防衛（`defense`）の 6 人ずつを登録する。戦績（`battles`・`wins`）と `url` も指定可能 |
| `edit_formation` | 指定 `id` の登録を更新する（戦績や `url` は `null` で消去可能） |
| `delete_formation` | 指定 `id` の登録を削除する |

生徒の指定には正式名（例: `"ホシノ（水着）"`）または SchaleDB ID（例: `10045`）を使います。ストライカー 4 人・スペシャル 2 人の順で指定し、役割不一致や同名生徒の曖昧一致はエラーとして候補一覧を返します。

### 2. ローカル HTTP の MCP サーバー

通常の GUI モードで起動している間、Rio はローカルループバック限定の Streamable HTTP MCP エンドポイント（既定: `http://127.0.0.1:4732/mcp`、`POST /mcp`）を待ち受けます。環境変数 `RIO_MCP_PORT` にポート番号を指定すると変更でき、`off`（または `false` / `none` / `disabled`）を指定すると無効化されます。

HTTP MCP では上記の編成管理 5 ツールに加えて、実行中の画面観察・UI 操作ツールを利用できます。

| ツール | 動作 |
| --- | --- |
| `get_game_state` | キャプチャ中のゲーム画面種別・フレームレート・認識結果・オーバーレイ案内状態を返す |
| `capture_screenshot` | ゲーム画面（オーバーレイ合成可）または Rio ウィンドウのスクリーンショットを取得する |
| `get_app_state` | 現在開いているタブ・選択中の候補・一時中断状態などの UI 状態を返す |
| `navigate` | タブ・サブタブ・設定画面の切り替えや生徒検索欄への入力を行う |
| `set_paused` | 画面読み取りの一時中断・再開を切り替える |
| `set_theme` | 表示テーマ（`auto` / `light` / `dark`）を切り替える |
| `select_choice` / `clear_choice` | 「対戦」タブの防衛・攻撃候補を選択または解除する |
| `set_barred` / `set_tier` | 生徒の「編成NG」や Tier を変更する |
