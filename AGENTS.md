# AGENTS.md — SmaX 開発ガイドライン

## プロジェクト概要
**SmaX** は、学術・研究向けグラフ作成ツール **Sma4Win** を参考にして Rust で再構築・開発している Windows 向けデスクトップアプリです。
mm 単位の正確なレイアウトで高品質な SVG を生成し、画面プレビューおよび SVG / PNG / TIFF（LZW・DPI 埋め込み）出力を行います。

## ディレクトリ・ファイル構成
- `Cargo.toml` / `Cargo.lock`: パッケージ定義・依存ロックファイル（バイナリクレートのため `Cargo.lock` も Git 管理する）
- `src/main.rs`: `eframe` / `egui` ベースの GUI 本体、インスペクタ UI、ドラッグ操作（凡例・テキスト・矢印）、ファイル監視（`notify`）、エクスポート処理
- `src/model.rs`: プロジェクト仕様（`ProjectSpec`）・軸（X / Y / U / R）・系列（`SeriesSpec`）・注釈・データ読み込み・TOML 保存/読込
- `src/analysis.rs`: 座標変換（線形スケール/オフセット、`meval` による任意数式変換、誤差伝播）およびカーブフィッティング（SVD 多項式、Levenberg-Marquardt による指数減衰・ガウス・ローレンツ）
- `src/render.rs`: SVG 生成エンジン、TeX 風ギリシャ文字・上付き/下付き・イタリック展開、`resvg` ラスタライズ、DPI 付き PNG / LZW TIFF 出力
- `github-upload/`: **GitHub アップロード用ステージングフォルダ**（`.gitignore` 対象）。リポジトリにアップロードする追跡ファイル一式をクリーンな状態でまとめる
- `releases/`: **リリース配布用 ZIP 出力先**（`.gitignore` 対象）。`SmaX-v<version>-win64.zip` などを配置する

## ビルド・実行手順
- リリースビルド（Windows MSVC 環境）:
  ```powershell
  cargo build --release
  ```
  生成物: `target/release/SmaX.exe`
- リリースビルド時は `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` によりコンソールウィンドウなしで起動する。
- 依存取得済みであれば `cargo build --release --offline` でオフラインビルド可能。

## リポジトリ運用・配布ルール
1. **Git 管理対象**
   - ソースコード、`Cargo.toml`、`Cargo.lock`、`README.md`、`LICENSE`、`AGENTS.md`、`.gitignore` をコミット対象とする。
   - `target/`、`github-upload/`、`releases/`、`*.exe`、`*.zip`、`*.pdb` は Git 管理に含めない。
2. **`github-upload/` フォルダの更新**
   - 将来的な GitHub へのアップロードを容易にするため、節目のコミット時やリリース時には、Git 追跡対象ファイルをそのまま `github-upload/` に同期する（不要な古いファイルは削除してクリーンな状態を保つ）。
3. **リリース版 ZIP の作成**
   - バージョン更新時や配布用ビルド作成時は、`releases/SmaX-v<version>-win64.zip` を作成する。
   - ZIP には原則 `SmaX.exe`、`README.md`、`LICENSE` を同梱する。

## 実装・コーディング規約
- **SVG 生文字列リテラル**: `#000000` や `#ffffff` のように `"` の直後に `#` が続く SVG 属性を書く場合、`r#"..."#` だと文字列が途中終了するため、必ず `r##"..."##` を使用する。
- **TOML 後方互換性**: `ProjectSpec` / `SeriesSpec` / `AxisSpec` などに新しいフィールドを追加するときは、既存の `.toml` プロジェクトや `%APPDATA%\SmaX\default_style.toml` を壊さないよう `#[serde(default)]` またはデフォルト関数を付与する。
- **フォント方針**:
  - グラフ描画（SVG / ラスタライズ）は `Arial, 'BIZ UDPGothic', sans-serif` を基本とする。
  - GUI は Windows の `BIZ UDPGothic` / `BIZ UDGothic` を優先し、メイリオ・游ゴシック・MS ゴシックへフォールバックする。
- **物理単位**: グラフの描画座標・線幅・フォントサイズ・マージンはすべて mm 単位で管理する。
- **変更前後の確認**: コード変更後は必ず `cargo build --release`（または `cargo check`）がエラーなく通ることを確認する。
