# slide-flow

`slide-flow` は，Marp markdown または Ipe PDF で作るスライドを管理する Rust 製 CLI です，スライド作業環境の作成，バージョン管理，HTML / PDF / OGP 画像のビルド，インデックス生成，旧 URL から canonical UUID ベース URL への migration を扱います，

[English](README.md)

## 必要なもの

- Rust と Cargo
- `marp` として実行できる Marp CLI，または `config.toml` で指定した別コマンド
- Ipe は任意です，`type = "ipe"` のスライドでのみ必要です，

## インストール

```bash
cargo install --git https://github.com/kentakom1213/slide-flow -f
```

## クイックスタート

```bash
slide-flow init
slide-flow slide add my-first-slide
slide-flow toc src/my-first-slide
slide-flow build src/my-first-slide
slide-flow project list
```

生成物は `config.toml` の `output_dir` に出力されます，デフォルトは `output/` です，

## コマンド

トップレベルのコマンドです，

```txt
slide-flow init
slide-flow build [<DIR>... | --all | --changed] [--force] [--dry-run]
slide-flow prepare [<DIR>... | --all | --changed] [--force] [--dry-run]
slide-flow check
slide-flow doctor
slide-flow clean [--cache] [--outputs] [--all]
slide-flow toc <DIR>... | --all | --changed
slide-flow bib <DIR>... | --all | --changed
slide-flow slide <COMMAND>
slide-flow project <COMMAND>
slide-flow images <COMMAND>
slide-flow prune <COMMAND>
slide-flow migrate <COMMAND>
```

スライド操作です，

```txt
slide-flow slide add <NAME> [--secret | --public] [--draft] [--type <marp|ipe>]
slide-flow slide show [NUMBER|DIR] [--verbose]
slide-flow slide archive <DIR>
```

プロジェクト操作です，

```txt
slide-flow project list
slide-flow project show
slide-flow project refresh
slide-flow project dashboard [--open] [--output FILE]
```

画像と pruning 操作です，

```txt
slide-flow images optimize <DIR>... | --all | --changed [--dry-run] [--force]
slide-flow images clean
slide-flow prune outputs [--dry-run]
slide-flow prune outputs --apply
```

移行操作です，

```txt
slide-flow migrate plan [DIR]
slide-flow migrate status
slide-flow migrate apply <DIR> --metadata-only
slide-flow migrate apply <DIR> --redirects-only
slide-flow migrate apply <DIR> --artifacts [--concurrent 4]
slide-flow migrate apply <DIR> --remove-legacy-artifacts
```

## プロジェクト構成

```txt
.
├── .marp/
│   └── themes/
├── src/
│   └── my-first-slide/
│       ├── images/
│       ├── slide.md
│       ├── slide.toml
│       └── v1/
│           ├── images/
│           ├── slide.md
│           └── slide.toml
├── output/
│   ├── index.html
│   ├── <stem>/
│   │   └── index.html
│   └── <stem>_v1.pdf
└── config.toml
```

## スライド作成

secret な Marp スライドを作ります，

```bash
slide-flow slide add my-first-slide
```

public なスライドを作ります，

```bash
slide-flow slide add public-talk --public
```

draft を作ります，

```bash
slide-flow slide add work-in-progress --draft
```

Ipe スライドを作ります，

```bash
slide-flow slide add figure-talk --type ipe
```

各スライドは `src/<name>/` に作られ，`slide.toml` を持ちます，Marp スライドは `slide.md`，Ipe スライドは `slide.ipe` と `slide.pdf` を使います，

## スライド管理

一覧を表示します，

```bash
slide-flow project list
```

メタデータと公開 URL を表示します，

```bash
slide-flow slide show
slide-flow slide show 1
slide-flow slide show src/my-first-slide
```

引数を省略すると，組み込みのインタラクティブ検索を開きます．名前や説明で検索し，Enter で選択，Esc でキャンセルできます．候補にはバージョン・形式・公開状態も表示されます．外部の検索ツールは不要です．非対話環境では番号またはディレクトリを指定してください．

標準出力では概要・最新版の URL・バージョン別 URL（新しい順）を表示します．`slide-flow slide show --verbose` で従来のメタデータと URL 一覧を確認できます．URL はローカルの設定から計算され，デプロイ済みかどうかは確認しません．

現在の版を保存して，新しい revision を始めます，

```bash
slide-flow slide archive src/my-first-slide
```

この操作は現在のファイルを `src/my-first-slide/v<version>/` にコピーし，`version` を増やして，作業用ファイルを再作成します，

## インデックスと文献情報

1 つのスライドにページ番号と目次を入れます，

```bash
slide-flow toc src/my-first-slide
```

全スライドを処理します，

```bash
slide-flow toc --all
```

スライドの文献情報を更新します，

```bash
slide-flow bib src/my-first-slide
```

## ビルド

1 つ以上のスライドをビルドします，

```bash
slide-flow build src/my-first-slide
slide-flow build src/my-first-slide src/another-slide
slide-flow build src/my-first-slide --concurrent 8
slide-flow build
slide-flow build --dry-run
slide-flow build --force
```

Marp スライドでは Marp CLI を呼び出し，HTML と PDF を生成します，Ipe スライドでは `slide.pdf` を出力先へコピーします，`src/<slide>/v*/` の archived version は versioned PDF としてビルドされます，`canonical-with-redirects` では archived Marp version の versioned HTML と OGP 画像も生成されます，

## 公開準備

標準の公開準備 pipeline を実行します，

```bash
slide-flow prepare
```

`prepare` はデフォルトで全管理対象スライドを対象にし，目次・文献情報の更新と差分ビルドを実行します．README は手動管理に変更し，従来の `--no-refresh` オプションは廃止しました．`--no-build` では公開成果物を変更せず，ソース側の準備だけを行います．対象と実行予定の処理は次で確認できます．

```bash
slide-flow prepare --dry-run
```

整形やデプロイは `slide-flow` の外で行う構成を推奨します．

```bash
slide-flow prepare --no-build
dprint fmt
slide-flow build --concurrent 4
# 利用しているホスティングサービスへ生成済み成果物をデプロイ
```

stale output pruning は明示的に実行することもできます，`--apply` を渡さない場合は dry-run として動作します，

```bash
slide-flow prune outputs --dry-run
slide-flow prune outputs --apply
```

## Path Strategy

`slide-flow` は 2 つの path strategy を持ちます，

- `legacy`: 従来挙動です，`custom_path` と canonical stem のすべてを実体出力先として扱います，
- `canonical-with-redirects`: 実体は canonical stem 側に出力し，alias 側には redirect HTML を出力します，

strategy は次の順で決まります，

```txt
slide.toml
> config.toml
> default legacy
```

project default の例です，

```toml
[build]
theme_dir = ".marp/themes"
marp_binary = "marp"
path_strategy = "legacy"
```

slide override の例です，

```toml
name = "my-first-slide"
version = 1
secret = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
custom_path = ["my-first-slide"]
path_strategy = "canonical-with-redirects"
```

### Legacy Output

`custom_path = ["my-first-slide"]` と `secret = "<uuid>"` を持つスライドでは，legacy は両方の stem に実体を出力します，

```txt
output/my-first-slide/index.html
output/<uuid>/index.html
output/my-first-slide.pdf
output/<uuid>.pdf
output/my-first-slide_v1.pdf
output/<uuid>_v1.pdf
```

### Canonical With Redirects Output

`canonical-with-redirects` では，実体は canonical stem 側に出力されます，`secret` がある場合，canonical stem は UUID です，ない場合は `name` です，

```txt
output/<uuid>/index.html
output/<uuid>/ogp.png
output/<uuid>/v1/index.html
output/<uuid>/v1/ogp.png
output/<uuid>_v1.pdf
output/<uuid>/pdf/index.html
output/<uuid>/pdf/v1/index.html
```

alias 側は redirect HTML になります，

```txt
output/my-first-slide/index.html
output/my-first-slide/v1/index.html
output/my-first-slide/pdf/index.html
output/my-first-slide/pdf/v1/index.html
```

公開用 `output/index.html` では alias URL が優先されます．Marp の canonical OGP 画像をサムネイルとして表示し，legacy と Ipe ではテキスト表示にフォールバックします．redirect HTML には canonical link，Open Graph metadata，Twitter Card metadata，JavaScript redirect が入ります，

canonical と alias の PDF URL はどちらも HTML redirect page です，これにより，利用者が PDF に遷移する前に social crawler が OGP metadata を読めます，

## Migration

既存スライドを `legacy` から `canonical-with-redirects` に移すときに使います，

変更予定を表示します，

```bash
slide-flow migrate plan
slide-flow migrate plan src/my-first-slide
```

生成物の状態を確認します，

```bash
slide-flow migrate status
```

`slide.toml` だけを更新します，

```bash
slide-flow migrate apply src/my-first-slide --metadata-only
```

alias redirect HTML だけを生成します，

```bash
slide-flow migrate apply src/my-first-slide --redirects-only
```

canonical artifact と redirects を生成します，

```bash
slide-flow migrate apply src/my-first-slide --artifacts
```

legacy alias artifact を削除します，

```bash
slide-flow migrate apply src/my-first-slide --remove-legacy-artifacts
```

`--remove-legacy-artifacts` は明示的に指定する必要があります，alias 側の旧 PDF とコピーされた `images/` を削除しますが，redirect 用の alias directory は残します，

## 設定

`config.toml` の例です，

```toml
name = "My Slides"
author = "Kenta Komoto"
base_url = "https://example.com/slides/"
output_dir = "output"

[template]
slide = "# New Slide\n"
index = ""
suffix = ""

[build]
theme_dir = ".marp/themes"
marp_binary = "marp"
path_strategy = "legacy"
```

`slide.toml` の例です，

```toml
name = "my-first-slide"
version = 1
secret = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
custom_path = ["my-first-slide"]
draft = false
description = "An introduction to the project."
title_prefix = "#"
type = "marp"
path_strategy = "canonical-with-redirects"
```

## License

`slide-flow` は MIT License です，詳細は [LICENSE](LICENSE) を参照してください，

## 差分ビルドと安全な公開

`build` はデフォルトで全スライドを走査し，内容・設定・テーマ・外部ツールなどのハッシュに基づき，変更されたスライドだけを再ビルドします．`--all` は互換性のため残しています．`--changed` は Git の未コミットの変更だけを対象にする従来のオプションです．コミット済みの変更や成果物の欠損も検出する通常の `build` を推奨します．`--force` で強制再ビルドできます．差分判定の単位はスライドルートで，過去バージョンも含まれます．

`build --dry-run` はファイルを変更せず，再ビルドの対象と理由を表示します（外部ツールのバージョン確認は実行します）．`prepare --dry-run` はソース更新の予定を表示します．`--no-toc --no-bib` を併用した場合はビルドの判定も表示します．dry-run はロックを取得しないため，同時に通常のビルドを実行しないでください．

通常のビルドでは別ディレクトリに成果物を作成し，すべての生成・検証が成功した場合に公開ディレクトリを置き換えます．中断された公開処理は次回のビルドで復旧します．デプロイはビルドの成功後に行い，公開ディレクトリの置き換えと並行して実行しないでください．画像の共有・重複排除と未使用画像の回収も行います．`images/optimized/` は自動生成専用です．

## メンテナンスと v0.6 への移行

```bash
slide-flow check          # 設定・公開パス・必要な入力ファイルの検証
slide-flow doctor         # 外部ツールとプロジェクトの確認
slide-flow clean          # 中断処理の復旧・一時ファイルの削除
slide-flow clean --cache  # 画像キャッシュ・差分ビルド状態も削除
slide-flow clean --outputs # ローカルの公開成果物を明示的に削除
slide-flow clean --all    # キャッシュと公開成果物を削除
```

通常の `clean` では公開成果物を削除しません．キャッシュ削除は `.slide-flow/cache/` 内に限定しています．`.slide-flow/` と生成済み公開ディレクトリは Git の管理対象外にしてください．更新後の初回ビルドでは差分ビルド状態が再構築されます．既存の公開 URL の変更は不要です．`secret` は非掲載 URL であり，アクセス制御ではありません．`check`・`doctor` は画像・外部依存関係・ブラウザの完全な動作検証ではありません．


### 非公開管理ページ

Draft・Unlisted を含む全スライドの管理用 HTML を生成します．

```sh
slide-flow project dashboard
slide-flow project dashboard --open
slide-flow project dashboard --output /var/lib/slides-dashboard/index.html
```

既定の出力先は `.slide-flow/dashboard.html` です．出力先を指定する場合は親ディレクトリを作成しておいてください．限定公開 URL を含むため，公開ディレクトリや Git に含めないでください．Unix では権限 0600 の一時ファイルから置換します．通常のビルドからは独立した明示的な操作です．URL はローカル設定から計算され，公開先での動作確認は行いません．ブラウザ起動には macOS の `open`，Linux の `xdg-open` を使用します．

既定の並び順は更新日時の降順です．スライドのディレクトリ（ソース・設定・画像・過去バージョンを含む）に対する最新コミットの author date を使用します．作成日時は `slide.toml` の初回追加コミット（名前変更も追跡）を使用します．いずれも Git 履歴に基づく近似であり，未コミットの編集は反映されません．日時不明のスライドは昇順・降順とも末尾に表示します．shallow clone では取得可能な更新履歴を使用し，作成日時は不明とします．名前順も選択できます．
