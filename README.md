# slide-flow

`slide-flow` is a Rust CLI for managing slide decks authored with Marp markdown or Ipe PDF sources. It creates slide workspaces, manages versions, builds HTML / PDF / OGP artifacts, updates tables of contents, and supports migration from legacy public paths to canonical UUID-backed paths with redirects.

[日本語版](README-ja.md)

## Requirements

- Rust and Cargo
- Marp CLI available as `marp`, or another command configured in `config.toml`
- Ipe is optional, only needed when using `type = "ipe"`

## Installation

```bash
cargo install --git https://github.com/kentakom1213/slide-flow -f
```

## Quick Start

```bash
slide-flow init
slide-flow slide add my-first-slide
slide-flow toc src/my-first-slide
slide-flow build src/my-first-slide
slide-flow project list
```

The generated output is written to `output_dir` from `config.toml`. The default is `output/`.

## Commands

Top-level commands:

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

Slide commands:

```txt
slide-flow slide add <NAME> [--secret | --public] [--draft] [--type <marp|ipe>]
slide-flow slide show [NUMBER|DIR] [--verbose]
slide-flow slide archive <DIR>
```

Project commands:

```txt
slide-flow project list
slide-flow project show
slide-flow project refresh
slide-flow project dashboard [--open] [--output FILE]
```

Image and pruning commands:

```txt
slide-flow images optimize <DIR>... | --all | --changed [--dry-run] [--force]
slide-flow images clean
slide-flow prune outputs [--dry-run]
slide-flow prune outputs --apply
```

Migration commands:

```txt
slide-flow migrate plan [DIR]
slide-flow migrate status
slide-flow migrate apply <DIR> --metadata-only
slide-flow migrate apply <DIR> --redirects-only
slide-flow migrate apply <DIR> --artifacts [--concurrent 4]
slide-flow migrate apply <DIR> --remove-legacy-artifacts
```

## Project Layout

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

## Creating Slides

Create a secret Marp slide:

```bash
slide-flow slide add my-first-slide
```

Create a public slide:

```bash
slide-flow slide add public-talk --public
```

Create a draft:

```bash
slide-flow slide add work-in-progress --draft
```

Create an Ipe slide:

```bash
slide-flow slide add figure-talk --type ipe
```

Each slide lives under `src/<name>/` and has a `slide.toml`. Marp slides use `slide.md`; Ipe slides use `slide.ipe` and `slide.pdf`.

## Managing Slides

List slides:

```bash
slide-flow project list
```

Show metadata and published URLs:

```bash
slide-flow slide show
slide-flow slide show 1
slide-flow slide show src/my-first-slide
```

Without a selector, `slide show` opens a built-in interactive fuzzy search. Search by name or description and select a slide with Enter; Esc cancels. Candidates also show version, type and publication status. No external search tool is required. In non-interactive environments, specify a number or directory.

The default output shows the slide summary, configured latest URLs and version-specific URLs (newest first). Use `slide-flow slide show --verbose` to retain the original raw metadata and full URL listing. URLs are derived from local metadata; deployment is not checked.

Archive the current version before starting a new revision:

```bash
slide-flow slide archive src/my-first-slide
```

This copies the current slide files into `src/my-first-slide/v<version>/`, increments `version`, and recreates the working slide files.

## Indexing and Bibliography

Add slide numbers and a table of contents to one slide:

```bash
slide-flow toc src/my-first-slide
```

Index all slides:

```bash
slide-flow toc --all
```

Update bibliography entries for a slide:

```bash
slide-flow bib src/my-first-slide
```

## Building

Build one or more slides:

```bash
slide-flow build src/my-first-slide
slide-flow build src/my-first-slide src/another-slide
slide-flow build src/my-first-slide --concurrent 8
slide-flow build
slide-flow build --dry-run
slide-flow build --force
```

For Marp slides, `slide-flow` invokes Marp and builds HTML and PDF artifacts. For Ipe slides, it copies `slide.pdf` into the output directory. Archived versions under `src/<slide>/v*/` are built as versioned PDFs; with `canonical-with-redirects`, archived Marp versions also get versioned HTML and OGP images.

## Preparing Publish Files

Run the standard publish preparation pipeline:

```bash
slide-flow prepare
```

By default, `prepare` targets all managed slides, updates current table of contents and bibliography, then builds incrementally and reconciles the output. README files are user-managed; the former `--no-refresh` flag has been removed. `prepare --no-build` updates sources without publishing. Preview the selected targets and planned steps:

```bash
slide-flow prepare --dry-run
```

A local publishing workflow keeps formatting and deployment outside `slide-flow`:

```bash
slide-flow prepare --no-build
dprint fmt
slide-flow build --concurrent 4
 # Deploy the generated output with your preferred hosting tool.
```

Stale output pruning can also be run explicitly. It defaults to dry-run unless `--apply` is passed:

```bash
slide-flow prune outputs --dry-run
slide-flow prune outputs --apply
```

## Path Strategies

`slide-flow` supports two path strategies:

- `legacy`: keeps the historical behavior. All `custom_path` values and the canonical stem are treated as real output locations.
- `canonical-with-redirects`: writes real artifacts under the canonical stem and writes redirect HTML under aliases.

The strategy is resolved in this order:

```txt
slide.toml
> config.toml
> default legacy
```

Project default:

```toml
[build]
theme_dir = ".marp/themes"
marp_binary = "marp"
path_strategy = "legacy"
```

Slide override:

```toml
name = "my-first-slide"
version = 1
secret = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
custom_path = ["my-first-slide"]
path_strategy = "canonical-with-redirects"
```

### Legacy Output

For a slide with `custom_path = ["my-first-slide"]` and `secret = "<uuid>"`, legacy builds write real artifacts for both stems:

```txt
output/my-first-slide/index.html
output/<uuid>/index.html
output/my-first-slide.pdf
output/<uuid>.pdf
output/my-first-slide_v1.pdf
output/<uuid>_v1.pdf
```

### Canonical With Redirects Output

With `canonical-with-redirects`, real artifacts are written under the canonical stem. If `secret` exists, the canonical stem is the UUID. Otherwise it is `name`.

```txt
output/<uuid>/index.html
output/<uuid>/ogp.png
output/<uuid>/v1/index.html
output/<uuid>/v1/ogp.png
output/<uuid>_v1.pdf
output/<uuid>/pdf/index.html
output/<uuid>/pdf/v1/index.html
```

Aliases become redirect HTML:

```txt
output/my-first-slide/index.html
output/my-first-slide/v1/index.html
output/my-first-slide/pdf/index.html
output/my-first-slide/pdf/v1/index.html
```

The public `output/index.html` prefers alias URLs and uses canonical OGP images as thumbnails for Marp slides. Legacy and Ipe slides have a text fallback. Redirect HTML includes canonical links, Open Graph metadata, Twitter Card metadata, and a JavaScript redirect.

PDF URLs under both canonical and alias paths are HTML redirect pages. This lets social crawlers read OGP metadata before users are redirected to the real PDF.

## Migration

Use migration commands when moving existing slides from `legacy` to `canonical-with-redirects`.

Preview planned changes:

```bash
slide-flow migrate plan
slide-flow migrate plan src/my-first-slide
```

Check current artifact status:

```bash
slide-flow migrate status
```

Update only `slide.toml`:

```bash
slide-flow migrate apply src/my-first-slide --metadata-only
```

Generate only alias redirect HTML:

```bash
slide-flow migrate apply src/my-first-slide --redirects-only
```

Build canonical artifacts and redirects:

```bash
slide-flow migrate apply src/my-first-slide --artifacts
```

Remove legacy alias artifacts:

```bash
slide-flow migrate apply src/my-first-slide --remove-legacy-artifacts
```

`--remove-legacy-artifacts` is intentionally explicit. It removes alias-side legacy PDFs and alias-side copied images, while keeping alias redirect directories.

## Configuration

Example `config.toml`:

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

Example `slide.toml`:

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

`slide-flow` is licensed under the MIT License. See [LICENSE](LICENSE) for details.

### Interrupted builds

Builds acquire a project-local lock in `.slide-flow/build.lock`. Keep `.slide-flow/` out of version control. Generated Markdown inputs are shared by all commands that use them and removed when the last command releases them. Ctrl+C/SIGTERM cancel active build jobs on Unix; a subsequent build recovers reserved `.slide-flow-build-<UUID>.md` files left by a forced termination. On Windows Ctrl+C cancels direct child processes; descendant-process cleanup is currently Unix-only. Temporary Markdown stays beside its existing reference base to preserve relative links. Normal builds stage outputs and recover interrupted publication transactions. Deploy only after a successful build. Use Rust 1.89 or newer (in addition to any dependency requirements).

### Publication preflight

Build, project refresh and output pruning reject malformed managed slide or archive configurations, conflicting generated paths and unsafe output locations. The output directory must be a dedicated project-relative directory. Nested aliases are allowed; the current pruner retains their top-level directories. An explicit archived build target selects its slide root and all versions, to prevent legacy latest aliases from being overwritten by an archive. Draft roots and draft archives are skipped by the build. Normal builds reconcile stale nested output files and remove draft artifacts. Mixed Marp/Ipe versions and changed canonical stems within a canonical slide's archive are rejected until their publication semantics are supported.

### Staged publication

A full rebuild constructs a complete generated snapshot in a sibling staging directory. Targeted builds copy the existing output into staging, replace selected artifacts, remove unclaimed paths outside managed asset directories, and verify that every expected generated file exists. If the snapshot is incomplete, use `build --all`. The public index is generated by build; `prepare --no-build` refreshes source metadata (TOC and bibliography) without changing published output. `output_dir` must be a dedicated generated directory; manually maintained files there are not preserved by a full build. Existing image cache files are reused independently of staging. A journal in `.slide-flow/publication.toml` allows the next build to recover an interrupted directory replacement. The two renames are not a single atomic exchange: do not deploy or read the output concurrently with publication, and always require a successful build before deployment. Manual project refresh, prune and migration remain separate operations; do not run migration concurrently with a build.

### Incremental builds

`build` checks all managed slides and rebuilds only dirty slide roots (including their archives). `--all` remains an explicit equivalent. Use `build --force` for a fresh full rebuild. The first build after upgrading creates `.slide-flow/build-state.toml`; do not commit it. Missing or changed output files invalidate reuse. Unchanged full builds do not replace the output directory or start rendering jobs (tool version probes may still run). Source content, project configuration, themes, tool identities, platform and selected environment values contribute to BLAKE3 fingerprints. Common Markdown, HTML, SVG and CSS file references to project-local files outside the slide directory are fingerprinted individually, rather than hashing all of src. Common input changes and rebuild reasons are logged. Unrecognized reference syntax, absolute paths and remote resources are not tracked exhaustively. Changes in remote resources, arbitrary dependencies outside those trees, browser internals and font file contents may require `--force`. Image cache entries now use content and optimizer identity; old cached files can be removed with the existing image cache command. Shared optimized assets are reconciled after incremental builds when all active slide inventories are available. State is saved after successful publication.

### Shared rendering and image assets

For each Marp version, PDF and OGP artifacts with identical content are rendered once and copied to their other publication paths. HTML is still rendered per path because relative links can differ. Raster optimization cache keys no longer depend on the source path. Public optimized assets use the BLAKE3 digest of the optimized bytes as their filename. A complete per-slide asset inventory permits incremental pruning of unused files in the reserved `images/optimized/` directory. Do not place manually maintained files in this directory or link to its internal hash filenames manually. After upgrading, run `build --all` once to regenerate the snapshot. Archive versions still share the root slide's incremental invalidation unit.

## Maintenance and upgrading to 0.6

`build` and `prepare` now select all managed slides when no target is given. Explicit directory targets and `--all` remain supported. `--changed` still selects uncommitted Git working-tree changes only; prefer the default content-based build, which also detects committed edits, configuration changes and missing outputs. `build --dry-run` reports rebuild decisions without writing project files or rendering slides (version probes still run). It is a read-only preview, not a lock-protected build; do not run it concurrently with a publisher. `prepare --dry-run` previews source preparation steps rather than predicting their exact changes. With `--no-toc --no-bib` it can also show the build decisions.

```bash
slide-flow check        # validate configuration, publication paths and required inputs
slide-flow doctor       # report configured tools and validate the project
slide-flow clean        # recover interrupted publication and remove reserved temporary files
slide-flow clean --cache # also clear image cache and build state
slide-flow clean --outputs # explicitly delete local generated output
slide-flow clean --all    # cache and outputs
```

`clean` preserves the output tree unless `--outputs` or `--all` is specified. Cache deletion is restricted to the dedicated `.slide-flow/cache/` subtree. The build lock is retained. Keep `.slide-flow/` and the generated output directory out of version control. The first build after upgrading regenerates local state; no changes to existing public slide URLs are required. `secret` paths are unlisted URLs, not access control. `check` and `doctor` are not guarantees that every external image or browser dependency can render successfully.


### Private dashboard

Generate a self-contained, private HTML catalog of all managed slides, including drafts and unlisted entries:

```sh
slide-flow project dashboard
slide-flow project dashboard --open
slide-flow project dashboard --output /var/lib/slides-dashboard/index.html
```

The default destination is `.slide-flow/dashboard.html`. Explicit output parents must already exist. Keep the dashboard outside public output and Git; it includes unlisted URLs. On Unix the file is replaced with a private 0600 temporary file. Generation is explicit and does not run as part of build. Serve it only over an access-controlled private network. URLs are computed from local metadata, not verified against the deployment. The browser opener uses `open` on macOS and `xdg-open` on Linux.

The default sort is newest update first, using the author timestamp of the latest Git commit affecting the slide directory (including sources, metadata, images and archives). Creation sorting uses the first Git addition of `slide.toml` (following renames). These are Git-history approximations, not filesystem timestamps; uncommitted edits do not change the dates. Unknown dates sort last in either direction. Shallow clones can show updates present in their available history, but creation dates are unknown. Name sorting remains available.
