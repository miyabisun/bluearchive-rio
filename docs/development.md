# 開発とメンテナンス

Rio のソースコードからビルド・検査を行う手順と、生徒データの更新・リリース・ローカル差し替え方法を説明します。

## ビルドと検査

[Rust](https://www.rust-lang.org/ja/tools/install)（`rustup`）を導入した環境でビルドできます。使用するツールチェインのバージョンは `rust-toolchain.toml` で指定しており、初回実行時に自動導入される仕組みです。ウィンドウ描画には [GPUI](https://www.gpui.rs/) を使用し、UI の設計規則は [DESIGN.md](../DESIGN.md) にまとめています。

```powershell
cargo build --release --locked
```

生成された実行ファイルは `target\release\bluearchive-rio.exe` に出力されます。

コミット前の一括検査は `sh tools/checks.sh` で実行します。内部では次の 3 コマンドが走ります。

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

クローン後に 1 回 `git config core.hooksPath .githooks` を実行しておくと、`main` ブランチや `v*` タグへの push 前に同じ検査が自動で動きます。

## 画面読み取りテストとフィクスチャ

`tests/` 配下の統合テスト（`history.rs`・`list.rs`・`opponent.rs`・`formation.rs`・`standby.rs`・`ranking.rs`）は、`tests/fixtures/` に置いた実ゲーム画面のスクリーンショットを読み取って検証します。

他プレイヤーの名前やプロフィール画像が写り込むため、`tests/fixtures/` の画像はリポジトリに含めていません。手元で画面読み取りの統合テストをすべて走らせる場合は、ローカルの `tests/fixtures/` に検証用スクリーンショットを配置します。

## 生徒データの更新と参照画像の再生成

ゲームに新しい生徒が実装されたときは、次の手順で組み込みデータを更新します。

1. `powershell -File tools/schaledb/update.ps1` を実行し、[SchaleDB](https://schaledb.com/) から日本版の生徒一覧（射程・遮蔽情報を含む）とアイコンを `data/schaledb/` に取得します。
2. 生徒名にこれまで登場しなかった新しい文字が含まれる場合は、[Noto Sans JP](https://github.com/notofonts/noto-cjk/tree/main/Sans/SubsetOTF/JP) の `NotoSansJP-Bold.otf` と `NotoSansJP-Regular.otf` を置いたフォルダを指定して `cargo run --example make_refs -- <フォントフォルダ>` を実行し、オーバーレイ用の文字画像（`data/words/`）と生徒名判定用の字形（`data/names/glyphs.*`）を再生成します（不足文字があるとテストで検出されます）。

`cargo run --example make_refs` を引数なしで実行すると、`tests/fixtures/` のスクリーンショットから各画面の題字・アイコン・数字・時刻・名札文字の手本画像（`data/`）を切り出し直します。手本画像には他プレイヤーの名前やアイコンが一切入らない領域だけを切り出します。

## リリース公開とローカル差し替え

リリースは Forgejo（`https://git.sis.jp/miyabisun/bluearchive-rio`）のタグと Releases で管理し、アプリ内の自己更新（SHA-256 検証付き）と Windows 実機へのローカル配備の両方に対応しています。

1. パッチバージョンを更新する（`Cargo.toml` と `Cargo.lock` の双方を整合更新）:
   ```powershell
   powershell -File tools/release/bump-patch.ps1
   ```
2. 検査を通し、`release: vX.Y.Z` コミットと `vX.Y.Z` タグを作成して push する:
   ```powershell
   sh tools/checks.sh
   git add Cargo.toml Cargo.lock
   git commit -m "release: vX.Y.Z"
   git tag vX.Y.Z
   git push origin main vX.Y.Z
   ```
3. Windows 実機でリリースビルドし、Forgejo Releases に実行ファイル（`bluearchive-rio-x86_64-pc-windows-msvc.exe`）と `.sha256` を公開する:
   ```powershell
   powershell -File tools/release/publish-release.ps1
   ```
   `publish-release.ps1` はローカルの環境変数 `FORGEJO_TOKEN` があれば直接 API を呼び出し、未設定時は `scp` と `ssh -n -o BatchMode=yes dev` 経由（`dev` 上の `~/.config/.secrets` の `FORGEJO_TOKEN`）で冪等に Release 作成と同名アセットの置換添付を行います。作業用の一時ファイルはアップロード後に即時削除します。
4. ビルド済みの実行ファイルで実機配備先（既定: `%LOCALAPPDATA%\Programs\bluearchive-rio\bluearchive-rio.exe`）を安全に差し替える:
   ```powershell
   powershell -File tools/release/deploy-local.ps1 -SkipBuild
   ```

`deploy-local.ps1` は配備先パスから実行中の `bluearchive-rio.exe` がある場合にウィンドウを閉じて終了を待ち、`.new` / `.old` 退避とロールバック付きで差し替えたあと再起動します（起動を抑止する場合は `-NoStart`、停止中から起動する場合は `-AlwaysStart` を指定可能）。退避した `.old` が残った場合も、次回起動時にアプリ側で自動的に掃除します。

アプリ内自己更新の参照先は既定で `https://git.sis.jp/miyabisun/bluearchive-rio` です。検証用に別のエンドポイントを指定したい場合は、環境変数 `BLUEARCHIVE_RIO_UPDATE_URL` で上書きできます。
