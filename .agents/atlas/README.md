# atlas

## What atlas is

atlas is this project's non-obvious briefing — decisions with their rationale, past incidents worth not repeating, hard constraints, pointers to external systems, ownership calls, canonical vocabulary, and the one approved tool per domain. Everything here is something a fresh reader can't derive from the code, git history, the repo's tracked `README.md`, or `.claude/rules/`. It's sharded into three entry surfaces — `context/`, `vocabulary/`, `tools/` — one file per entry, no merged file, no render step: the files under each directory are the read surface directly. A fourth directory, `credentials/`, holds local test/build secrets and is not an entry surface — see below. Skipping the entry surfaces means re-arguing a decision that's already settled, or re-discovering a footgun someone already hit.

The anchor is `vision.md` — a single prose doc recording why this project exists, what it optimizes for, where authority sits, and what success means. The entry surfaces serve it: entries are recorded in service of the vision, and an entry that diverges from it carries a `tension:` line naming the divergence rather than being rejected. Written and revised only through `/atlas-vision`; `/atlas-recall` leads every digest with a compressed summary of it. Not an entry — no frontmatter, no slug, no kind.

## Layout

```
.agents/atlas/
├── README.md     # this file
├── vision.md     # the anchor — written by /atlas-vision, not an entry
├── context/      # one folder per kind — one file per entry inside it
│   ├── decision/
│   ├── pitfall/
│   ├── constraint/
│   └── reference/
├── vocabulary/   # canonical terms + names to avoid — one file per entry
├── tools/        # approved tool per domain — one file per entry
└── credentials/  # NOT an entry surface — see below
    └── creds.json
```

`README.md` was copied in by `/atlas-init` at scaffold time and never regenerates — edit it directly if this project's practice diverges from what's written here. Filenames under each directory are kebab-case slugs; the slug is the entry's identity, so two entries never share one within the same surface.

`context/` is the one surface with a second level: an entry lives in the folder named for its `kind`, so browsing stays scannable as the pile grows. The `kind` field stays in the frontmatter — the folder mirrors it, and the two must agree. Slugs are unique across the whole of `context/`, not just within a kind folder, because `[[wiki-links]]` and `relatedTerms` resolve by slug alone. A kind folder only exists once something is filed in it; none are created empty. `vocabulary/` and `tools/` have no `kind` and stay flat.

### `credentials/` is different

`credentials/creds.json` holds local test and build credentials — bearer tokens for MCP servers, API keys for a Swagger endpoint, and the like. It is not an entry:

- JSON, not one-file-per-entry Markdown. No frontmatter, nothing to read as an entry.
- Never searched or returned by `/atlas-recall`, and never quoted into a response, a log, or a tool result. Read a value in-shell and write it straight to its destination.
- Scaffolded empty, never overwritten.
- Stays gitignored even if the rest of this atlas gets carved out of `.gitignore` for tracking — the carve-out has to explicitly re-exclude it, or committing the atlas ships every token in the file.

## Frontmatter schemas

### Context — `context/<kind>/<slug>.md`

```yaml
---
title: Short human title
kind: decision | pitfall | constraint | reference
trigger: when designing a form     # optional — atlas-recall greps this
appliesTo:                          # optional — file globs
  - "apps/web/**/*.tsx"
relatedTerms:                       # optional — slugs in vocabulary/
  - budget-entry
url: https://internal.docs/x        # optional — where the thing actually lives
tension: violates X — because Y     # optional — divergence from vision.md
---

# {title}

Prose body.
```

`title` and `kind` are required, and `kind` also names the folder the file sits in. `kind` is one of:

```
decision   — non-obvious architecture / design choice with tradeoff
pitfall    — past incident, surprising behavior, footgun
constraint — hard requirement (compliance, contract, cost, deadline)
reference  — pointer to external system + purpose
```

`trigger`, `appliesTo`, and `relatedTerms` are optional match surfaces `atlas-recall` searches — an entry with none of the three is invisible to auto-consultation, findable only by browsing its kind folder.

`url` is optional: where an agent goes to read more — an internal docs site, a package registry page, a Swagger UI, a dashboard, an upstream repo. Most natural on `kind: reference`, but any entry can carry one — a `pitfall` pointing at the upstream bug report is a good use. If reaching the URL needs a token, put the link here and the secret in `credentials/creds.json` — never both in one place.

`tension` is optional and context-only: a one-liner naming how the entry diverges from `vision.md`. Tension never blocks recording — an entry at odds with the vision is exactly what a future reader needs surfaced. Only written when a vision doc exists and the divergence is confirmed; `/atlas-recall` prints it on matches, `/atlas-cleanup` flags it when a vision rewrite strands it. On `vocabulary/` and `tools/`, divergence is named in the body prose instead — those schemas carry no such key.

### Migrating an existing atlas off `gotcha` / `stakeholder`

An atlas seeded before this project retired `stakeholder` and renamed `gotcha`
to `pitfall` carries the old names. To bring it current: rename
`context/gotcha/` to `context/pitfall/` and change `kind: gotcha` to `kind:
pitfall` in each moved file; refile any `context/stakeholder/` entry as `kind:
reference` naming the owner, or delete it. Slugs are unchanged by this move, so
`[[wiki-links]]` and `relatedTerms` keep resolving — an entry whose slug itself
contains the word `gotcha` stays as-is too, unless renamed separately. See
[the entry format](references/entry-format.md) for the full procedure.

### Vocabulary — `vocabulary/<term-slug>.md`

```yaml
---
term: budget entry
canonical: subscription entry
avoid: [bill, subscription, expense]
appliesTo:
  - "apps/web/**"
  - "packages/core/**"
---

Definition. When to use, when not to.
```

`term` names the concept being disambiguated; `canonical` is what to call it instead; `avoid` lists names that should never be reintroduced.

### Tools — `tools/<domain-slug>.md`

```yaml
---
domain: forms
approved: "@tanstack/react-form"
alternatives: [react-hook-form]
reason: brief why-not
---

Usage notes. `[[related-context-slug]]` links.
```

One file per domain (`forms`, `orm`, `validation`, `http-client`, …). `reason` documents why the alternatives lost, not why the approved pick is good — the usage notes carry that.

## Read patterns

Search across all three entry surfaces with `/atlas-recall <query>`. It leads every digest with a compressed summary of `vision.md`, then matches on `trigger`, `appliesTo` (against whatever files the task touches), `relatedTerms`, and title/term text, and hands back the matching entries with their paths. Fire it before starting non-trivial work — a new form, a new endpoint, a dependency pick, a bug that feels familiar — so something already decided doesn't get silently re-decided. `vision.md` is the preamble, never a match; `credentials/` is never part of that search, and nothing should quote its contents back into a response.

Without the skill, every entry surface is just files in a directory: `ls context/pitfall/`, `ls context/**/*.md`, `ls tools/` all work directly. Note the extra level on `context/` — a glob that stops at `context/*.md` finds nothing.

## Write patterns

- **`/atlas-vision`** — capture or revise `vision.md`. Reach for it when the project's direction gets settled or shifts; reruns revisit chosen dimensions and diff against the current text.
- **`/atlas-update`** — add or edit a `context/` entry. Reach for it right after a decision gets made, a pitfall gets understood, or a hard constraint surfaces.
- **`/atlas-modeling`** — add or edit a `vocabulary/` entry. Reach for it when a term is ambiguous or the same concept is being called two different things.
- **`/atlas-tools <domain>`** — add, edit, or look up a `tools/` entry. Reach for it when picking a dependency for a domain, or when the approved one is being debated.

Every write overwrites its target file in place — there's no hand-maintained history field on any surface. Git carries prior state when the atlas is tracked; an untracked atlas keeps only the current version. Stale entries get flagged by `/atlas-cleanup`, not hand-deleted.

## Invariants

Nothing enforces these automatically — the entry's author is the enforcement. Hold them on every write:

- Required fields present on every entry: `title` + `kind` on context, `term` + `canonical` on vocabulary, `domain` + `approved` on tools.
- `kind` is one of the four above, and the entry sits in the folder that names it.
- Filenames are kebab-case, derived from `title` / `term` / `domain`.
- No slug used twice anywhere under `context/`, kind folders included — `[[wiki-links]]` and `relatedTerms` resolve by slug alone.
- Every `relatedTerms` slug resolves to a real `vocabulary/<slug>.md`, and every `[[wiki-link]]` to a real entry on some surface.
- `url`, when present, is an `http(s)://…` link with no token in it.
- `tension`, when present, sits on a context entry only, names a real divergence from an existing `vision.md`, and was confirmed — never inferred. Divergence never blocks the entry itself.
- Optional keys are omitted when empty, never written as `[]` or `""`.
- No history field, on any surface, ever.
- `vision.md` carries no frontmatter and is written only by `/atlas-vision`.

`credentials/creds.json` is outside all of it — not Markdown, not an entry, never read as one.

`/atlas-cleanup` catches the subset that goes wrong *after* a write — a `relatedTerms` slug that broke when something else got renamed, two files that collided on a slug, an `appliesTo` glob whose files have moved. It can't catch a malformed entry at the moment it's written; that's on whoever writes it.

## When to add entries

- **`context/`** — a decision just got made that a future reader would otherwise re-argue; an incident is now understood and shouldn't get rediscovered the hard way; a hard constraint is shaping what's buildable; an external system needs a pointer (add `url`); ownership of a domain decides scope.
- **`vocabulary/`** — the same concept has two names in the codebase or the conversation; a term is vague enough that two people would define it differently.
- **`tools/`** — the approved tool for a domain is being picked for the first time, debated, or swapped. A domain is any concern the project made one choice for, CLIs and workflow tooling included.

None of these fitting is a real answer too — a small atlas of high-signal entries beats a bloated one nobody reads.
