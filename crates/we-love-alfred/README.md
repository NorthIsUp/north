# we-love-alfred

Alfred Script Filters in async Rust, mostly configured in TOML.

Each keystroke is answered from a cached menu. A detached copy of the binary
rebuilds the menu in the background, so only the very first run waits for the
network.

```rust,no_run
use we_love_alfred::{Item, Menu, Workflow};

#[tokio::main(flavor = "current_thread")]
async fn main() -> we_love_alfred::Result<()> {
    Workflow::load("workflow.toml")
        .await?
        // Extra items for the cached menu, gathered concurrently with the built-in ones.
        .provider(|| async { Ok(vec![Item::url("Status", "https://status.example.com")]) })
        // Live answers for `deploy …`, bypassing the cache.
        .keyword("deploy", |rest| async move { Ok(Menu::default().or_message(&format!("no deploys for {rest:?}"))) })
        .run(std::env::args().skip(1))
        .await
}
```

A workflow is a list of [`Feature`]s: the config's routes and items, your
handlers, then the built-in integrations (sources, Okta, Tailscale, updates,
GitHub). `run` handles one invocation:

1. A feature claims an internal command (`github-refresh`, `okta-login`,
   `self-update`, `db-populate`), or `--no-cache` rebuilds the menu.
2. Every feature's background upkeep runs, such as refreshing stale PRs.
3. The first feature that claims the query answers it live.
4. Everything else is filtered from the cached menu; a cache miss builds it
   from every feature's items.

Every workflow also answers `update` (with an `[update]` table) and `clear cache`, on their own
or after any keyword (`py update`, `ruff clear cache`), before any route can claim them.
With `[update] window = true`, `update` also offers an Alfred 6 progress window: copy
`assets/update.alfredui` into the workflow (set `bin` in its `scripts/update`), and add an External
Trigger with id `we-love-update` connected to an Alfred UI object pointing at `update.alfredui`.

`assets/docs.alfredui` is a search window for any workflow: a search field and results on the left,
the selected result's `open <url>` page on the right, ⏎ opens it in the browser. Copy it in, set
`bin` and `keyword` (the search it runs, e.g. `pydocs`) in `scripts/search`, and launch it from a
Keyword or External Trigger connected to an Alfred UI object; the typed query arrives as `args[0]`.

Implement `Feature` and add it with `.feature(…)` for anything the config
can't express.

## Config

Every string is a template:
- `{name}` reads `[vars]` or a loop binding.
- `{name.field}` reaches into a table.
- `{env.NAME}` reads the environment.
- `{name:-fallback}` uses the fallback when the value is missing or empty.
- `{{` and `}}` are literal braces.

```toml
cache = "my-workflow"          # default: $alfred_workflow_bundleid

[vars]
user = "{env.USER}"
aws = "123456789012.signin.aws.amazon.com"
region = "us-east-1"

# Items: exactly one of url / exec / arg.
[[item]]
title = "Errors"
subtitle = "Sentry"
url = "https://example.sentry.io"
icon = { clearbit = "sentry.io" }

[[item]]
title = "Update"
exec = ["osascript", "-e", 'tell application id "com.runningwithcrayons.Alfred" to search "my update"']
match = "update upgrade"

# `each` repeats an item for every combination of its lists.
[[item]]
title = "{account.name} — {service}"
url = "https://{aws}/start/#/console?account_id={account.id}&destination=https://{region}.console.aws.amazon.com/{service}"
icon = [{ path = "./icons/Arch_*{service}*" }, { path = "./icons/aws.png" }]   # first that resolves
each.account = [{ id = "123456789012", name = "prod" }]
each.service = ["s3", "rds", "iam"]

# Routes answer matching queries live: replace the process...
[[route]]
keywords = { icd10 = "icd10", rx = "rxnorm" }      # first word -> {keyword}, {value}, {rest}
exec = ["/bin/zsh", "--no-rcs", "-c", 'source ./codes.zsh "$1" "$2"', "_", "{value}", "{rest}"]
env = { codes_arg_prefix = "copy:" }

# ...or show items, with regex captures as {0}, {1}, … and named groups.
[[route]]
pattern = '(?i)^mrn-?(\d{10})$'
[[route.item]]
title = "Open MRN-{1}"
url = "https://ehr.example.com/patients/MRN-{1}"

# ...or query SQLite: each row renders the items, its columns bound as {column}.
[[route]]
keywords = { icd10 = "icd10", snomed = "snomed" }
db = "codes.db"                # relative to the workflow folder, opened read-only
cache_copy = true              # query a cache copy: iCloud may evict synced workflow files
# Templates here see [vars], {keyword} and {value} only. The query text is bound, never
# spliced: :query (raw), :fts ("heart"* "attack"*), :words (lowercased), :first.
sql = "select title, code from {value} where {value} match :fts order by rank limit 50"
empty_sql = "select title, code from {value} limit 50"   # when the query has no words
[[route.item]]
title = "{title}"
arg = "copy:{code}"
copy = "{code}"
uid = ""                       # no uid: Alfred won't reorder results by past picks

# Build a query route's database when it's missing (a spinner shows until it's ready), and
# optionally rebuild it in the background:
[[route]]
keywords = { who = "" }
db = "~/.cache/alfred/people.db"
sql = "select name, role from people where people match :fts"
error = "People search failed"     # title of the row shown when the query fails
refresh_every = 86400              # seconds; rebuilt in the background once older
populate = { url = "https://example.com/people.json", jq = ".people[]", table = "people", fts = true }
# or: populate = { command = ["ruff", "rule", "--all", "--output-format", "json"], table = "rules", fts = true }
# or a list, appended into the same table; a failing source is skipped unless all fail:
#   populate = [{ url = "…", jq = "…", table = "rules" }, { command = […], jq = "…", table = "rules" }]
# or: populate = "people", a Rust function: Workflow::populate("people", |db| async { … })
[[route.item]]
title = "{name}"
arg = "{name}"

[github]                       # `prs [@author] [terms]`, `#<number|text>`, a bare number
repo = "owner/app"

[update]                       # background checks + `update` live progress view
repo = "owner/my-workflow"
asset = "MyWorkflow.alfredworkflow"

[okta]                         # app tiles; a connect item until signed in
org = "https://example.okta.com"
client_id = "0oa..."

[tailscale]                    # tagged peers that answer, plus subnet routers
tag = "tag:k8s"
routes = true

[sources]                      # one item per path and installed editor
paths = ["~/src/app", "~/src/libs/*"]

# Remote icon archives, read lazily: the index once, then only the icons used.
[icon_packs.gcp]
url = "https://services.google.com/fh/files/misc/google-cloud-legacy-icons.zip"

[[item]]
title = "BigQuery"
url = "https://console.cloud.google.com/bigquery"
icon = [{ pack = "gcp/bigquery.png" }, { clearbit = "cloud.google.com" }]   # <pack>/<file glob>
```

Icon sources:

| key | resolves to |
| --- | --- |
| `path` | a file; with `*`, the first case-insensitive match |
| `glyph` | an SF Pro glyph rendered with `ImageMagick` |
| `app` | an app's icon, converted with `sips` |
| `clearbit` | a domain's Clearbit logo |
| `url` | a downloaded image |
| `favicon` | the page's favicon |
| `filetype` | the icon for a UTI |
| `fileicon` | the icon of a file |
| `pack` | `<pack>/<file glob>` from an `[icon_packs]` archive, fetched by HTTP range |

URL items default to `favicon`, and exec items to the `terminal` glyph.

## Building blocks

Everything `Workflow` does is available on its own:

| piece | what it does |
| --- | --- |
| `Item::url`, `Item::exec`, `Item::new` | builders for menu items |
| `Menu::build(items, &icons)` | resolves icons concurrently |
| `Menu::filter(query)` | Alfred-style ranking |
| `Cache` | `read`, atomic `write`, throttled background `refresh` |
| `Job` | a detached run reporting progress; `Status::menu` draws the spinner and progress bar |
| `github::PullRequestCache` | open PRs from `gh` |
| `update::Updater` | updates from GitHub releases |
| `okta::Okta` | Okta app tiles |
| `tailscale::Tailscale` | tailnet services |

```rust
use we_love_alfred::{Item, Menu};

let item = |title: &str| Item { title: title.into(), ..Item::default() };
let menu = Menu::from_iter([item("Hello"), item("Other")]);
assert_eq!(menu.filter("hello").items, [item("Hello")]);
```

**Query filtering.** Every query token must be a case-insensitive subsequence
of an item's `match` text, or of its `title` when there's no `match`. Results
rank by title word prefix, then title substring, then `match` substring, then
scattered letters. Filtered output drops Alfred's `cache` field, so Alfred
never reuses one query's results for another.

**Cache location.** Caches live in `$XDG_CACHE_HOME/alfred/`. Without that
variable they go in `~/.cache/alfred/` if `~/.cache` exists, otherwise
`/tmp/alfred/`.

**Background refresh.** A file lock and the `<cache>.refresh.pid` marker allow
at most one rebuild launch per minute, counting failed launches. The
"clear cache" item stops a pending refresh and deletes:
- the menu cache
- the icon cache
- this workflow's Alfred cache directory
- `*.cache` files in this workflow's data directory

It leaves settings and other workflows alone.
