//! Executable architecture invariants (see `docs/architecture.md`, "Executable invariants").
//!
//! Guard 1: dependency budget and pure-core boundary (`Cargo.lock` graph, transitive).
//! Guard 2: process-spawn confinement and git-env scrubbing (lexical source scan of `src/`).
//! Guard 4: self-board hygiene. Guard 3 (JSON wire contract) lives in `crates/cli/tests/contracts.rs`.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Error;
use kalibr_core::work_item::{Board, Priority, WorkItem, WorkItemMeta, WorkItemState};
use serde::Deserialize;

// ---------------------------------------------------------------------------------------------
// Guard 1: dependency budget & pure core boundary
// ---------------------------------------------------------------------------------------------

/// Crates that must not appear anywhere in the workspace dependency graph.
const FORBIDDEN_CRATES: &[&str] = &[
    "tokio",
    "async-std",
    "smol",
    "reqwest",
    "hyper",
    "git2",
    "rusqlite",
    "sqlx",
    "openssl",
    "ureq",
];

/// Packages that must not be reachable (directly or transitively) from `kalibr-core`.
const CORE_FORBIDDEN_DEPS: &[&str] = &["clap", "clap_builder", "clap_derive", "clap_lex", "kalibr"];

#[derive(Deserialize)]
struct CargoLock {
    #[serde(default)]
    package: Vec<LockPackage>,
}

#[derive(Deserialize)]
struct LockPackage {
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
}

impl LockPackage {
    fn label(&self) -> String {
        if self.version.is_empty() {
            self.name.clone()
        } else {
            format!("{} {}", self.name, self.version)
        }
    }
}

/// Resolve a `Cargo.lock` dependency entry (`"name"`, `"name 1.2.3"` or
/// `"name 1.2.3 (source)"`) to package indices. A bare name matches every version and a
/// versioned entry every source; a `(source)` qualifier must equal the package's `source`.
fn resolve_lock_entry(packages: &[LockPackage], entry: &str) -> Vec<usize> {
    let mut parts = entry.split_whitespace();
    let name = parts.next().unwrap_or("");
    let version = parts.next();
    let rest: Vec<&str> = parts.collect();
    let source = (!rest.is_empty()).then(|| {
        rest.join(" ")
            .trim_start_matches('(')
            .trim_end_matches(')')
            .to_string()
    });
    packages
        .iter()
        .enumerate()
        .filter(|(_, pkg)| {
            pkg.name == name
                && version.is_none_or(|v| pkg.version == v)
                && source
                    .as_deref()
                    .is_none_or(|s| pkg.source.as_deref() == Some(s))
        })
        .map(|(idx, _)| idx)
        .collect()
}

/// Breadth-first walk of the lock graph from every `kalibr-core` package. Returns the first
/// dependency chain that reaches a package forbidden for the core, if any.
fn find_core_boundary_violation(packages: &[LockPackage]) -> Result<Option<Vec<String>>, String> {
    let roots: Vec<usize> = packages
        .iter()
        .enumerate()
        .filter(|(_, pkg)| pkg.name == "kalibr-core")
        .map(|(idx, _)| idx)
        .collect();
    if roots.is_empty() {
        return Err("package `kalibr-core` not found".to_string());
    }

    let mut visited = vec![false; packages.len()];
    let mut parent: Vec<Option<usize>> = vec![None; packages.len()];
    let mut queue: VecDeque<usize> = VecDeque::new();
    for &root in &roots {
        visited[root] = true;
        queue.push_back(root);
    }

    while let Some(current) = queue.pop_front() {
        for entry in &packages[current].dependencies {
            let resolved = resolve_lock_entry(packages, entry);
            if resolved.is_empty() {
                return Err(format!(
                    "dependency `{entry}` of `{}` is not a package in the lock file",
                    packages[current].label()
                ));
            }
            for next in resolved {
                if visited[next] {
                    continue;
                }
                visited[next] = true;
                parent[next] = Some(current);
                if CORE_FORBIDDEN_DEPS.contains(&packages[next].name.as_str()) {
                    let mut chain = vec![packages[next].label()];
                    let mut cursor = next;
                    while let Some(prev) = parent[cursor] {
                        chain.push(packages[prev].label());
                        cursor = prev;
                    }
                    chain.reverse();
                    return Ok(Some(chain));
                }
                queue.push_back(next);
            }
        }
    }
    Ok(None)
}

fn check_dependency_budget(
    lockfile_path: &str,
    lockfile_text: &str,
    core_toml_path: &str,
    core_toml_text: &str,
) -> Result<(), String> {
    let lock: CargoLock = toml::from_str(lockfile_text)
        .map_err(|err| format!("failed to parse {lockfile_path}: {err}"))?;

    for pkg in &lock.package {
        if FORBIDDEN_CRATES.contains(&pkg.name.as_str()) {
            return Err(format!(
                "dependency budget violation in `{lockfile_path}`: forbidden crate `{}` is in the dependency graph \
                 (AGENTS.md: \"Synchronous by default. Do not add tokio, async-std, or async runtimes\" / \
                 \"Zero LLM / transcript coupling\" / \"Never introduce a parallel lock registry or state database\" / \
                 \"Small dependency budget\")",
                pkg.name
            ));
        }
    }

    match find_core_boundary_violation(&lock.package) {
        Err(msg) => {
            return Err(format!(
                "dependency budget violation in `{lockfile_path}`: {msg}"
            ));
        }
        Ok(Some(chain)) => {
            return Err(format!(
                "pure core boundary violation in `{lockfile_path}`: `kalibr-core` depends on `{}` via {} \
                 (docs/architecture.md §1: \"crates/core (kalibr-core): pure synchronous Rust library ... no CLI formatting, no UI, no network calls\"; \
                 AGENTS.md: \"Small dependency budget\")",
                chain.last().map(String::as_str).unwrap_or(""),
                chain.join(" -> ")
            ));
        }
        Ok(None) => {}
    }

    let core_manifest: toml::Value = toml::from_str(core_toml_text)
        .map_err(|err| format!("failed to parse {core_toml_path}: {err}"))?;
    let Some(root_table) = core_manifest.as_table() else {
        return Err(format!(
            "dependency budget violation in `{core_toml_path}`: manifest root is not a TOML table"
        ));
    };

    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(table) = root_table.get(section).and_then(toml::Value::as_table) {
            check_manifest_dep_table(core_toml_path, section, table)?;
        }
    }
    if let Some(targets) = root_table.get("target").and_then(toml::Value::as_table) {
        for (target_cfg, target_val) in targets {
            if let Some(target_table) = target_val.as_table() {
                for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(table) = target_table.get(section).and_then(toml::Value::as_table) {
                        let ctx = format!("target.{target_cfg}.{section}");
                        check_manifest_dep_table(core_toml_path, &ctx, table)?;
                    }
                }
            }
        }
    }

    Ok(())
}

fn check_manifest_dep_table(
    core_toml_path: &str,
    section: &str,
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), String> {
    for (dep_key, dep_val) in table {
        let pkg_name = dep_val
            .as_table()
            .and_then(|t| t.get("package"))
            .and_then(toml::Value::as_str)
            .unwrap_or(dep_key.as_str());
        for forbidden in [dep_key.as_str(), pkg_name] {
            if CORE_FORBIDDEN_DEPS.contains(&forbidden) {
                return Err(format!(
                    "pure core boundary violation in `{core_toml_path}` [{section}]: `kalibr-core` must not depend on `{forbidden}` \
                     (docs/architecture.md §1: \"crates/core (kalibr-core): pure synchronous Rust library ... no CLI formatting\"; \
                     AGENTS.md: \"Small dependency budget\")"
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Guard 2: process-spawn confinement and git-env scrubbing (lexical source scan)
// ---------------------------------------------------------------------------------------------
//
// A deliberately simple, strict *lexical convention* over `crates/core/src/**/*.rs`, not a
// proof. Source is first masked: comments and string/char literals (cooked, raw, byte) are
// blanked so text inside them can neither satisfy nor confuse a rule.
//
//   (a) Allowlist keyed by module (`SPAWN_ALLOWLIST`). `Command::new(` may appear only in:
//       - `git.rs`: any function (subject to rule b);
//       - `gate.rs`: only the named private shell builders (`shell_command`, both cfgs),
//         and only with the literal program `"sh"` / `"cmd"` (never `"git"`).
//       `Command` is never imported under an alias (`Command as X`), anywhere. Any function
//       returning `Command` must be an allowlisted builder, in every module.
//   (b) Every other construction -- a `Command::new(` or *any mention* of an allowlisted
//       builder (call, bare function reference, turbofish) -- must be the initializer of
//       `let mut <x> = ...;` and the very next statement must be
//       `[path::]scrub_git_env(&mut <x>);`, in the same block. Builders themselves never
//       execute (`.output(` / `.status(` / `.spawn(` / `.exec(`).
//
// Known limits (documented in docs/architecture.md): macros that build the executable name or
// the whole command dynamically; `type C = Command;` aliases; a scrubbed command that is
// mutated afterwards (e.g. `.env("GIT_DIR", ..)`; `git.rs` legitimately applies per-call
// overrides after the scrub); returning a `Command` through a wrapper type or alias; and exotic
// brace/const-generic function headers. `"git".to_string()` outside the allowlist is caught
// only by rule (a).

enum SpawnScope {
    /// Any function of the module may construct commands, subject to rule (b).
    AnyFunction,
    /// Only the named private builders may construct commands, with one of `programs`.
    Builders {
        functions: &'static [&'static str],
        programs: &'static [&'static str],
    },
}

struct ModulePolicy {
    path: &'static str,
    scope: SpawnScope,
}

const SPAWN_ALLOWLIST: &[ModulePolicy] = &[
    ModulePolicy {
        path: "crates/core/src/git.rs",
        scope: SpawnScope::AnyFunction,
    },
    ModulePolicy {
        path: "crates/core/src/gate.rs",
        scope: SpawnScope::Builders {
            functions: &["shell_command"],
            programs: &["sh", "cmd"],
        },
    },
];
const SCRUB_FN: &str = "scrub_git_env";
const EXEC_METHODS: &[&str] = &["output", "status", "spawn", "exec"];
const CONFINEMENT_RULE: &str = "docs/architecture.md §3: every git call runs as `git -C <repo>` through crates/core/src/git.rs with repository-selection variables removed; \
     AGENTS.md invariant 1: \"Single source of truth = Git + files\"";

fn mask_range(out: &mut Vec<u8>, bytes: &[u8], start: usize, end: usize) {
    for &b in &bytes[start..end] {
        out.push(if b == b'\n' { b'\n' } else { b' ' });
    }
}

/// End offset (exclusive) of a raw string literal (`r".."`, `r#".."#`, `br".."`, `cr".."`)
/// starting at `i`, or `None` if `i` does not start one (`r#ident`, plain identifiers, ...).
fn raw_string_end(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return None;
    }
    let mut j = i;
    if matches!(bytes.get(j), Some(b'b' | b'c')) {
        j += 1;
    }
    if bytes.get(j) != Some(&b'r') {
        return None;
    }
    j += 1;
    let mut hashes = 0;
    while bytes.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    let mut k = j + 1;
    while k < bytes.len() {
        if bytes[k] == b'"' && bytes[k + 1..].iter().take_while(|&&b| b == b'#').count() >= hashes {
            return Some(k + 1 + hashes);
        }
        k += 1;
    }
    Some(bytes.len())
}

/// End offset (exclusive) of a cooked string literal whose opening quote is at `i`.
fn cooked_string_end(bytes: &[u8], i: usize) -> usize {
    let mut k = i + 1;
    while k < bytes.len() {
        match bytes[k] {
            b'\\' => k += 2,
            b'"' => return k + 1,
            _ => k += 1,
        }
    }
    bytes.len()
}

/// End offset (exclusive) of a char literal whose opening quote is at `i`, or `None` when the
/// quote starts a lifetime or label.
fn char_literal_end(src: &str, i: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let next = i + 1;
    match bytes.get(next)? {
        b'\\' => {
            let mut k = next + 2;
            while k < bytes.len() && bytes[k] != b'\n' {
                if bytes[k] == b'\'' {
                    return Some(k + 1);
                }
                k += 1;
            }
            None
        }
        b'\'' => None,
        _ => {
            let ch = src.get(next..)?.chars().next()?;
            let after = next + ch.len_utf8();
            (bytes.get(after) == Some(&b'\'')).then_some(after + 1)
        }
    }
}

/// Blank out comments and string/char literals (same byte length, newlines preserved).
fn mask_rust_source(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |p| i + p);
            mask_range(&mut out, bytes, i, end);
            i = end;
        } else if rest.starts_with(b"/*") {
            let mut depth = 0usize;
            let mut k = i;
            while k < bytes.len() {
                if bytes[k..].starts_with(b"/*") {
                    depth += 1;
                    k += 2;
                } else if bytes[k..].starts_with(b"*/") {
                    depth -= 1;
                    k += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    k += 1;
                }
            }
            mask_range(&mut out, bytes, i, k);
            i = k;
        } else if let Some(end) = raw_string_end(bytes, i) {
            mask_range(&mut out, bytes, i, end);
            i = end;
        } else if bytes[i] == b'"' {
            let end = cooked_string_end(bytes, i);
            mask_range(&mut out, bytes, i, end);
            i = end;
        } else if bytes[i] == b'\''
            && let Some(end) = char_literal_end(src, i)
        {
            mask_range(&mut out, bytes, i, end);
            i = end;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// `true` iff `ident` starts at `i` as a whole word.
fn ident_at(bytes: &[u8], i: usize, ident: &str) -> bool {
    let id = ident.as_bytes();
    i <= bytes.len()
        && bytes[i..].starts_with(id)
        && (i == 0 || !is_ident_byte(bytes[i - 1]))
        && bytes.get(i + id.len()).is_none_or(|&b| !is_ident_byte(b))
}

fn word_positions(bytes: &[u8], ident: &str) -> Vec<usize> {
    let mut hits = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if ident_at(bytes, i, ident) {
            hits.push(i);
            i += ident.len();
        } else {
            i += 1;
        }
    }
    hits
}

/// `Command :: new (` with arbitrary whitespace; returns `(offset of Command, offset of '(')`.
fn find_command_new(bytes: &[u8]) -> Vec<(usize, usize)> {
    word_positions(bytes, "Command")
        .into_iter()
        .filter_map(|pos| {
            let colons = skip_ws(bytes, pos + "Command".len());
            if !bytes[colons..].starts_with(b"::") {
                return None;
            }
            let new = skip_ws(bytes, colons + 2);
            if !ident_at(bytes, new, "new") {
                return None;
            }
            let open = skip_ws(bytes, new + 3);
            (bytes.get(open) == Some(&b'(')).then_some((pos, open))
        })
        .collect()
}

/// Offset of the `)` matching the `(` at `open`.
fn matching_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (k, &b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

/// `Command as X` (alias import); returns the offset of `Command`.
fn find_command_aliases(bytes: &[u8]) -> Vec<usize> {
    word_positions(bytes, "Command")
        .into_iter()
        .filter(|&pos| ident_at(bytes, skip_ws(bytes, pos + "Command".len()), "as"))
        .collect()
}

fn preceded_by_fn_keyword(bytes: &[u8], pos: usize) -> bool {
    let mut j = pos;
    while j > 0 && bytes[j - 1].is_ascii_whitespace() {
        j -= 1;
    }
    j >= 2 && ident_at(bytes, j - 2, "fn")
}

/// Method calls `. name (` for any of `names`.
fn find_method_calls(bytes: &[u8], names: &[&str]) -> Vec<usize> {
    let mut hits = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'.' {
            continue;
        }
        let start = skip_ws(bytes, i + 1);
        for name in names {
            if ident_at(bytes, start, name)
                && bytes.get(skip_ws(bytes, start + name.len())) == Some(&b'(')
            {
                hits.push(i);
            }
        }
    }
    hits
}

struct FnItem {
    name: String,
    is_pub: bool,
    returns_command: bool,
    body_start: usize,
    body_end: usize,
}

/// Locate every `fn name ... { body }` in masked source. `fn(` pointer types are not items.
fn find_fn_items(masked: &str) -> Vec<FnItem> {
    struct Pending {
        name: String,
        header_start: usize,
        is_pub: bool,
    }
    let bytes = masked.as_bytes();
    let mut items = Vec::new();
    let mut open: Vec<(usize, FnItem)> = Vec::new();
    let mut pending: Option<Pending> = None;
    let (mut braces, mut parens, mut brackets) = (0usize, 0usize, 0usize);
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'(' => parens += 1,
            b')' => parens = parens.saturating_sub(1),
            b'[' => brackets += 1,
            b']' => brackets = brackets.saturating_sub(1),
            b';' if parens == 0 && brackets == 0 => pending = None,
            b'{' => {
                braces += 1;
                if parens == 0
                    && brackets == 0
                    && let Some(p) = pending.take()
                {
                    let header = &masked[p.header_start..i];
                    let returns_command = header
                        .find("->")
                        .is_some_and(|arrow| ident_in(&header[arrow..], "Command"));
                    open.push((
                        braces,
                        FnItem {
                            name: p.name,
                            is_pub: p.is_pub,
                            returns_command,
                            body_start: i + 1,
                            body_end: i + 1,
                        },
                    ));
                }
            }
            b'}' => {
                if open.last().is_some_and(|(depth, _)| *depth == braces)
                    && let Some((_, mut item)) = open.pop()
                {
                    item.body_end = i;
                    items.push(item);
                }
                braces = braces.saturating_sub(1);
            }
            b'f' if ident_at(bytes, i, "fn") => {
                let name_start = skip_ws(bytes, i + 2);
                let starts_ident = bytes
                    .get(name_start)
                    .is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_');
                if name_start > i + 2 && starts_ident {
                    let name_end = (name_start..bytes.len())
                        .find(|&k| !is_ident_byte(bytes[k]))
                        .unwrap_or(bytes.len());
                    let seg_start = (0..i)
                        .rev()
                        .find(|&k| matches!(bytes[k], b';' | b'{' | b'}'))
                        .map_or(0, |k| k + 1);
                    pending = Some(Pending {
                        name: masked[name_start..name_end].to_string(),
                        header_start: i,
                        is_pub: ident_in(&masked[seg_start..i], "pub"),
                    });
                    i = name_end;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    items
}

fn ident_in(haystack: &str, ident: &str) -> bool {
    !word_positions(haystack.as_bytes(), ident).is_empty()
}

fn enclosing_fn(fns: &[FnItem], pos: usize) -> Option<usize> {
    fns.iter()
        .enumerate()
        .filter(|(_, f)| f.body_start <= pos && pos < f.body_end)
        .min_by_key(|(_, f)| f.body_end - f.body_start)
        .map(|(idx, _)| idx)
}

/// Offset just after the `;`, `{` or `}` that precedes the statement containing `pos`.
fn statement_start(bytes: &[u8], pos: usize) -> usize {
    (0..pos)
        .rev()
        .find(|&k| matches!(bytes[k], b';' | b'{' | b'}'))
        .map_or(0, |k| k + 1)
}

/// Offset of the `;` ending the statement that contains `pos` (nesting-aware).
fn statement_end(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (k, &b) in bytes.iter().enumerate().skip(pos) {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.checked_sub(1)?,
            b';' if depth == 0 => return Some(k),
            _ => {}
        }
    }
    None
}

/// `<x>` when the statement containing `pos` is exactly `let mut <x> = [a::b::]<pos ...>`.
fn let_mut_binding(masked: &str, pos: usize) -> Option<String> {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let start = statement_start(masked.as_bytes(), pos);
    let mut prefix = masked[start..pos].trim_end();
    while let Some(stripped) = prefix.strip_suffix("::") {
        prefix = stripped.trim_end().trim_end_matches(is_ident).trim_end();
    }
    let before_eq = prefix.strip_suffix('=')?.trim_end();
    let head = before_eq.trim_end_matches(is_ident);
    let name = &before_eq[head.len()..];
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    if !head.ends_with(char::is_whitespace) {
        return None;
    }
    let after_let = head.trim_end().strip_suffix("mut")?;
    if !after_let.ends_with(char::is_whitespace) {
        return None;
    }
    (after_let.trim() == "let").then(|| name.to_string())
}

/// `true` iff the statement starting at/after `after` is `[a::b::]scrub_git_env(&mut <var>[,]);`.
fn scrub_statement_follows(masked: &str, after: usize, var: &str) -> bool {
    let bytes = masked.as_bytes();
    let mut j = skip_ws(bytes, after);
    loop {
        let end = (j..bytes.len())
            .find(|&k| !is_ident_byte(bytes[k]))
            .unwrap_or(bytes.len());
        if end == j {
            return false;
        }
        let next = skip_ws(bytes, end);
        if bytes[next..].starts_with(b"::") {
            j = skip_ws(bytes, next + 2);
            continue;
        }
        if &masked[j..end] != SCRUB_FN {
            return false;
        }
        j = next;
        break;
    }
    let punct = |j: usize, token: u8| (bytes.get(j) == Some(&token)).then(|| skip_ws(bytes, j + 1));
    let Some(j) = punct(j, b'(') else {
        return false;
    };
    let Some(mut j) = punct(j, b'&') else {
        return false;
    };
    if !ident_at(bytes, j, "mut") {
        return false;
    }
    j = skip_ws(bytes, j + 3);
    if !ident_at(bytes, j, var) {
        return false;
    }
    j = skip_ws(bytes, j + var.len());
    if let Some(next) = punct(j, b',') {
        j = next;
    }
    punct(j, b')').and_then(|j| punct(j, b';')).is_some()
}

/// Rule (b) for one construction at `pos`.
fn check_let_scrub(rel_path: &str, masked: &str, pos: usize, what: &str) -> Result<(), String> {
    let found = match let_mut_binding(masked, pos) {
        None => "it is not the initializer of `let mut <x> = ...;`".to_string(),
        Some(var) => match statement_end(masked.as_bytes(), pos) {
            None => "its statement is not terminated".to_string(),
            Some(end) if scrub_statement_follows(masked, end + 1, &var) => return Ok(()),
            Some(_) => format!("the next statement is not `{SCRUB_FN}(&mut {var});`"),
        },
    };
    Err(format!(
        "Git subprocess confinement violation in `{rel_path}`: {what} must be bound as `let mut <x> = ...;` and followed immediately by the statement `{SCRUB_FN}(&mut <x>);` in the same block, but {found} ({CONFINEMENT_RULE})"
    ))
}

fn check_module(
    rel_path: &str,
    content: &str,
    policy: Option<&ModulePolicy>,
    policies: &[ModulePolicy],
) -> Result<(), String> {
    let masked = mask_rust_source(content);
    let bytes = masked.as_bytes();
    let err = |msg: String| {
        Err(format!(
            "Git subprocess confinement violation in `{rel_path}`: {msg} ({CONFINEMENT_RULE})"
        ))
    };

    if !find_command_aliases(bytes).is_empty() {
        return err(
            "`std::process::Command` is imported under an alias (`Command as ...`), which would hide `Command::new(` from the scan; import it by its own name"
                .to_string(),
        );
    }

    let no_names: &[&str] = &[];
    let (builder_names, programs) = match policy.map(|p| &p.scope) {
        Some(SpawnScope::Builders {
            functions,
            programs,
        }) => (*functions, *programs),
        _ => (no_names, no_names),
    };
    let fns = find_fn_items(&masked);
    for f in fns.iter().filter(|f| f.returns_command) {
        if !builder_names.contains(&f.name.as_str()) {
            return err(format!(
                "`fn {}` returns `Command` but is not an allowlisted builder of this module (allowlisted builders here: {builder_names:?}); a returned command escapes the let/scrub convention",
                f.name
            ));
        }
        if f.is_pub {
            return err(format!(
                "builder `fn {}` must be private to its module",
                f.name
            ));
        }
    }

    let constructions = find_command_new(bytes);
    let Some(policy) = policy else {
        if !constructions.is_empty() {
            let allowed: Vec<&str> = policies.iter().map(|p| p.path).collect();
            return err(format!(
                "`Command::new(` is outside the process-spawn allowlist {allowed:?}; route subprocesses through `git::git_output`"
            ));
        }
        return Ok(());
    };

    for &(pos, open) in &constructions {
        if matches!(policy.scope, SpawnScope::Builders { .. }) {
            let inside_builder = enclosing_fn(&fns, pos)
                .is_some_and(|idx| builder_names.contains(&fns[idx].name.as_str()));
            if !inside_builder {
                return err(format!(
                    "`Command::new(` is only allowed inside the allowlisted builder(s) {builder_names:?} of this module"
                ));
            }
            let argument = matching_paren(bytes, open)
                .and_then(|close| content.get(open + 1..close))
                .unwrap_or("")
                .trim()
                .trim_end_matches(',')
                .trim();
            if !programs.iter().any(|p| argument == format!("\"{p}\"")) {
                return err(format!(
                    "the argument of `Command::new(` in an allowlisted builder must be exactly one of the literals {programs:?}, found `{argument}`"
                ));
            }
        } else {
            check_let_scrub(rel_path, &masked, pos, "`Command::new(`")?;
        }
    }

    for name in builder_names {
        for pos in word_positions(bytes, name) {
            if !preceded_by_fn_keyword(bytes, pos) {
                check_let_scrub(
                    rel_path,
                    &masked,
                    pos,
                    &format!("a use of builder `{name}` (call, bare reference or turbofish)"),
                )?;
            }
        }
    }
    for f in fns
        .iter()
        .filter(|f| builder_names.contains(&f.name.as_str()))
    {
        if !find_method_calls(&bytes[f.body_start..f.body_end], EXEC_METHODS).is_empty() {
            return err(format!(
                "builder `fn {}` must only build a command, never execute it",
                f.name
            ));
        }
    }
    Ok(())
}

/// `files` are `(repo-relative path with '/', source)`. Every allowlisted module must be
/// present (a stale allowlist fails).
fn check_process_confinement(
    files: &[(&str, &str)],
    policies: &[ModulePolicy],
) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for &(rel_path, content) in files {
        let policy = policies.iter().find(|p| p.path == rel_path);
        if policy.is_some() {
            seen.insert(rel_path);
        }
        check_module(rel_path, content, policy, policies)?;
    }
    for policy in policies {
        if !seen.contains(policy.path) {
            return Err(format!(
                "Git subprocess confinement violation: allowlisted module `{}` was not found in `crates/core/src/**/*.rs`; \
                 update SPAWN_ALLOWLIST in crates/core/tests/invariants.rs if it moved",
                policy.path
            ));
        }
    }
    Ok(())
}

fn collect_rs_files(dir: &Path, src_root: &Path, out: &mut Vec<(String, String)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        panic!("cannot read directory {}", dir.display());
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            panic!("cannot read directory entry in {}", dir.display());
        };
        paths.push(entry.path());
    }
    paths.sort();

    for path in paths {
        if path.is_dir() {
            collect_rs_files(&path, src_root, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let Ok(rel) = path.strip_prefix(src_root) else {
                panic!(
                    "path {} is not under {}",
                    path.display(),
                    src_root.display()
                );
            };
            let rel_norm = format!(
                "crates/core/src/{}",
                rel.to_string_lossy().replace('\\', "/")
            );
            let Ok(text) = fs::read_to_string(&path) else {
                panic!("cannot read {}", path.display());
            };
            out.push((rel_norm, text));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Guard 4: self-board hygiene
// ---------------------------------------------------------------------------------------------

fn check_board_hygiene(board_result: kalibr_core::error::Result<Board>) -> Result<(), String> {
    let board = board_result.map_err(|err| {
        format!(
            "self-board hygiene violation in `.delivery.toml` / `docs/work-items`: {err} \
             (AGENTS.md invariant 1: \"Single source of truth = Git + files. Backlog lives in Markdown+TOML files\")"
        )
    })?;
    if !board.cycles.is_empty() {
        return Err(format!(
            "self-board hygiene violation in `docs/work-items`: dependency cycles detected {:?} \
             (AGENTS.md invariant 1: \"Single source of truth = Git + files\")",
            board.cycles
        ));
    }
    let mut seen_ids = BTreeSet::new();
    for item in &board.items {
        if !seen_ids.insert(item.meta.id.as_str()) {
            return Err(format!(
                "self-board hygiene violation in `docs/work-items`: duplicate work item `{}`",
                item.meta.id
            ));
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum SelfBoardOutcome {
    /// The checkout has no `.git` file or directory at its root (e.g. a source tarball).
    SkippedNoGitMetadata,
    Verified,
}

/// `.git` may be a directory (clone) or a file (linked worktree, submodule).
fn has_git_metadata(repo_root: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(repo_root.join(".git")) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!(
            "self-board hygiene violation: cannot inspect `.git` under {}: {err}",
            repo_root.display()
        )),
    }
}

/// Skips only when there is no git metadata at all; once `.git` exists, every config, git
/// discovery or board failure is a violation.
fn check_self_board(repo_root: &Path) -> Result<SelfBoardOutcome, String> {
    if !has_git_metadata(repo_root)? {
        return Ok(SelfBoardOutcome::SkippedNoGitMetadata);
    }
    let config = ProjectConfig::load(repo_root).map_err(|err| {
        format!(
            "self-board hygiene violation: failed to load `.delivery.toml` in {}: {err}",
            repo_root.display()
        )
    })?;
    check_board_hygiene(Board::load(repo_root, &config))?;
    Ok(SelfBoardOutcome::Verified)
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Exclusively created temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        loop {
            let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kalibr-invariants-{label}-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", path.display()),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[test]
fn guard_1_dependency_budget_enforced() {
    let core_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = core_dir.join("../..");
    let lock_path = workspace_root.join("Cargo.lock");
    let core_toml_path = core_dir.join("Cargo.toml");

    let Ok(lock_text) = fs::read_to_string(&lock_path) else {
        panic!("cannot read {}", lock_path.display());
    };
    let Ok(core_toml_text) = fs::read_to_string(&core_toml_path) else {
        panic!("cannot read {}", core_toml_path.display());
    };

    if let Err(msg) = check_dependency_budget(
        "Cargo.lock",
        &lock_text,
        "crates/core/Cargo.toml",
        &core_toml_text,
    ) {
        panic!("{msg}");
    }
}

#[test]
fn guard_1_negative_fixtures_catch_forbidden_crates_and_core_boundary() {
    let clean_core_toml = "[package]\nname = \"kalibr-core\"\n[dependencies]\nserde = \"1\"\n";
    let clean_lock = "version = 4\n\
        [[package]]\nname = \"kalibr-core\"\nversion = \"0.1.0\"\ndependencies = [\"serde\"]\n\
        [[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n";
    let check = |lock: &str, toml: &str| {
        check_dependency_budget("Cargo.lock", lock, "crates/core/Cargo.toml", toml)
    };

    assert!(
        check(clean_lock, clean_core_toml).is_ok(),
        "clean fixture must pass"
    );

    for crate_name in FORBIDDEN_CRATES {
        let bad_lock =
            format!("{clean_lock}\n[[package]]\nname = \"{crate_name}\"\nversion = \"1.0.0\"\n");
        let res = check(&bad_lock, clean_core_toml);
        assert!(
            matches!(&res, Err(msg) if msg.contains("Cargo.lock") && msg.contains(crate_name) && msg.contains("AGENTS.md")),
            "expected forbidden crate `{crate_name}` to be caught, got {res:?}"
        );
    }

    let package = |name: &str, version: &str, deps: &[&str]| {
        let deps: Vec<String> = deps.iter().map(|d| format!("\"{d}\"")).collect();
        format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{version}\"\ndependencies = [{}]\n",
            deps.join(", ")
        )
    };
    let lock_of = |packages: &[String]| format!("version = 4\n{}", packages.join("\n"));

    // Direct edge core -> clap.
    let direct = lock_of(&[
        package("kalibr-core", "0.1.0", &["clap 4.6.10"]),
        package("clap", "4.6.10", &[]),
    ]);
    let res = check(&direct, clean_core_toml);
    assert!(
        matches!(&res, Err(msg) if msg.contains("Cargo.lock") && msg.contains("kalibr-core") && msg.contains("clap")),
        "expected direct kalibr-core -> clap to be caught, got {res:?}"
    );

    // Transitive edge core -> helper -> clap.
    let transitive = lock_of(&[
        package("kalibr-core", "0.1.0", &["helper"]),
        package("helper", "1.0.0", &["clap"]),
        package("clap", "4.6.10", &[]),
    ]);
    let res = check(&transitive, clean_core_toml);
    assert!(
        matches!(&res, Err(msg) if msg.contains("kalibr-core 0.1.0 -> helper 1.0.0 -> clap 4.6.10")),
        "expected transitive core -> helper -> clap to be caught with its chain, got {res:?}"
    );

    // Deep chain through the workspace CLI crate name.
    let deep = lock_of(&[
        package("kalibr-core", "0.1.0", &["a"]),
        package("a", "1.0.0", &["b"]),
        package("b", "1.0.0", &["c"]),
        package("c", "1.0.0", &["kalibr 0.1.0"]),
        package("kalibr", "0.1.0", &[]),
    ]);
    let res = check(&deep, clean_core_toml);
    assert!(
        matches!(&res, Err(msg) if msg.contains("a 1.0.0 -> b 1.0.0 -> c 1.0.0 -> kalibr 0.1.0")),
        "expected deep chain to kalibr to be caught, got {res:?}"
    );

    // Version-qualified entries: only helper 2.0.0 reaches clap, and core uses it.
    let versions = [
        package("helper", "1.0.0", &[]),
        package("helper", "2.0.0", &["clap"]),
        package("clap", "4.6.10", &[]),
    ];
    let uses_v2 = lock_of(
        &[
            vec![package("kalibr-core", "0.1.0", &["helper 2.0.0"])],
            versions.to_vec(),
        ]
        .concat(),
    );
    let res = check(&uses_v2, clean_core_toml);
    assert!(
        matches!(&res, Err(msg) if msg.contains("helper 2.0.0 -> clap")),
        "expected helper 2.0.0 -> clap to be caught, got {res:?}"
    );

    // ... while core using helper 1.0.0 must not be blamed for helper 2.0.0's edges.
    let uses_v1 = lock_of(
        &[
            vec![package("kalibr-core", "0.1.0", &["helper 1.0.0"])],
            versions.to_vec(),
        ]
        .concat(),
    );
    let res = check(&uses_v1, clean_core_toml);
    assert!(
        res.is_ok(),
        "helper 1.0.0 is clean and must not inherit helper 2.0.0 edges, got {res:?}"
    );

    // Same name and version from two different sources: the `(source)` qualifier decides.
    let sourced = |name: &str, version: &str, source: &str, deps: &[&str]| {
        let deps: Vec<String> = deps.iter().map(|d| format!("\"{d}\"")).collect();
        format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{source}\"\ndependencies = [{}]\n",
            deps.join(", ")
        )
    };
    let (good_src, evil_src) = (
        "registry+https://good.example/index",
        "git+https://evil.example/helper",
    );
    let two_sources = |core_dep: &str| {
        lock_of(&[
            package("kalibr-core", "0.1.0", &[core_dep]),
            sourced("helper", "1.0.0", good_src, &[]),
            sourced("helper", "1.0.0", evil_src, &["clap"]),
            package("clap", "4.6.10", &[]),
        ])
    };
    let res = check(
        &two_sources(&format!("helper 1.0.0 ({good_src})")),
        clean_core_toml,
    );
    assert!(
        res.is_ok(),
        "the clean source must not inherit the other source's edges, got {res:?}"
    );
    let res = check(
        &two_sources(&format!("helper 1.0.0 ({evil_src})")),
        clean_core_toml,
    );
    assert!(
        matches!(&res, Err(msg) if msg.contains("helper 1.0.0 -> clap 4.6.10")),
        "the source-qualified edge to the other package must be followed, got {res:?}"
    );
    let res = check(&two_sources("helper 1.0.0"), clean_core_toml);
    assert!(
        res.is_err(),
        "an unqualified entry is ambiguous and must conservatively cover both sources"
    );

    // A dangling dependency entry is a lock-file problem, not a silent pass.
    let dangling = lock_of(&[package("kalibr-core", "0.1.0", &["ghost 9.9.9"])]);
    let res = check(&dangling, clean_core_toml);
    assert!(
        matches!(&res, Err(msg) if msg.contains("ghost 9.9.9") && msg.contains("Cargo.lock")),
        "expected dangling entry to be reported, got {res:?}"
    );

    // Manifest-level checks (renamed `package = "clap"`, dev-dependency on `kalibr`).
    let toml_with_clap = "[package]\nname = \"kalibr-core\"\n[dependencies]\ncli_parser = { package = \"clap\", version = \"4\" }\n";
    let res = check(clean_lock, toml_with_clap);
    assert!(
        matches!(&res, Err(msg) if msg.contains("crates/core/Cargo.toml") && msg.contains("clap")),
        "expected clap in crates/core/Cargo.toml to be caught, got {res:?}"
    );
    let toml_with_kalibr =
        "[package]\nname = \"kalibr-core\"\n[dev-dependencies]\nkalibr = { path = \"../cli\" }\n";
    let res = check(clean_lock, toml_with_kalibr);
    assert!(
        matches!(&res, Err(msg) if msg.contains("crates/core/Cargo.toml") && msg.contains("kalibr")),
        "expected kalibr in crates/core/Cargo.toml to be caught, got {res:?}"
    );
}

#[test]
fn guard_2_process_confinement_enforced() {
    let core_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = core_dir.join("src");

    let mut owned = Vec::new();
    collect_rs_files(&src_dir, &src_dir, &mut owned);
    let borrowed: Vec<(&str, &str)> = owned
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();

    if let Err(msg) = check_process_confinement(&borrowed, SPAWN_ALLOWLIST) {
        panic!("{msg}");
    }
}

const GIT_RS: &str = "crates/core/src/git.rs";
const GATE_RS: &str = "crates/core/src/gate.rs";
const OTHER_RS: &str = "crates/core/src/work_item.rs";
const GIT_ONLY: &[ModulePolicy] = &[ModulePolicy {
    path: GIT_RS,
    scope: SpawnScope::AnyFunction,
}];

/// `git_output` as it exists in git.rs.
const GIT_OK: &str = r#"
use std::process::Command;

pub fn scrub_git_env(cmd: &mut Command) {
    for var in GIT_REPO_SELECTION_ENV.iter() {
        cmd.env_remove(var);
    }
}

pub fn git_output(repo_root: &Path, args: &[&str]) -> Result<String> {
    let command = format!("git {}", args.join(" "));
    let mut cmd = Command::new("git");
    scrub_git_env(&mut cmd);
    let output = cmd
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .output()
        .map_err(|source| Error::Git { command: command.clone(), message: source.to_string() })?;
    Ok(String::new())
}
"#;

/// `run_gate` and the two cfg'd builders as they exist in gate.rs.
const GATE_OK: &str = r#"
use std::process::{Command, Stdio};

pub fn run_gate(repo_root: &Path) -> Result<GateReport> {
    let mut cmd = shell_command(&command);
    crate::git::scrub_git_env(&mut cmd);
    cmd.current_dir(repo_root);
    let mut child = cmd.spawn().map_err(|source| Error::GateSpawn { source })?;
    Ok(report)
}

#[cfg(not(windows))]
fn shell_command(command: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command);
    cmd
}

#[cfg(windows)]
fn shell_command(command: &str) -> Command {
    use std::os::windows::process::CommandExt;

    let mut cmd = Command::new("cmd");
    cmd.arg("/S").arg("/C").raw_arg(format!("\"{command}\""));
    cmd
}
"#;

#[test]
fn guard_2_positive_fixtures_accept_legitimate_patterns() {
    let git_only = |src: &str| check_process_confinement(&[(GIT_RS, src)], GIT_ONLY);
    assert_eq!(git_only(GIT_OK), Ok(()));
    assert_eq!(
        check_process_confinement(&[(GIT_RS, GIT_OK), (GATE_RS, GATE_OK)], SPAWN_ALLOWLIST),
        Ok(())
    );

    // Helpers the parallel `review` lot adds (`run_git`): scrub right after construction, the
    // per-call overrides applied *after* the scrub, a method calling it, and a second command
    // written with odd whitespace, a trailing comma and a qualified scrub call.
    let review_lot = format!(
        "{GIT_OK}\n{}",
        r#"
fn run_git(repo_root: &Path, args: &[&str], env: &[(&str, &OsStr)]) -> Result<Vec<u8>> {
    use std::process::Stdio;

    let mut cmd = Command::new("git");
    scrub_git_env(&mut cmd);
    cmd.envs(env.iter().copied()).arg("-C").arg(repo_root).stdout(Stdio::piped());
    let mut child = cmd.spawn()?;
    Ok(Vec::new())
}

impl Snapshot {
    fn second(&self) -> Result<()> {
        let mut second = Command :: new (
            "git",
        );
        crate::git::scrub_git_env (
            &mut second ,
        );
        let _ = second.status();
        Ok(())
    }
}
"#
    );
    assert_eq!(git_only(&review_lot), Ok(()));

    // The `check` lot only calls `git::git_output`; `"git"` strings and mentions of
    // `Command::new("git")` in docs, comments and literals outside the allowlist are fine.
    let check_lot = r##"
//! Never call `Command::new("git")` here; use `git::git_output`.
use crate::git;

/// Mentions Command::new("git") in a doc comment.
pub fn doctor(repo: &Path) -> Result<()> {
    // Command::new("git") in a line comment
    /* and Command::new("git") in a /* nested */ block comment */
    let _ = git::git_output(repo, &["log", "--format=%B"])?;
    let _ = "Command::new(\"git\")";
    let _ = r#"Command::new("git") and "quotes" and }"#;
    let _ = b"Command::new";
    let _ = '{';
    Ok(())
}
"##;
    assert_eq!(
        check_process_confinement(&[(GIT_RS, GIT_OK), (OTHER_RS, check_lot)], GIT_ONLY),
        Ok(())
    );

    // Braces, quotes and lifetimes in literals must not shift statement or function boundaries.
    let tricky = r####"
use std::process::Command;
struct Hook { cb: fn(i32) -> i32 }
pub fn tricky<'a>(label: &'a str) -> Result<()> {
    let _open = '{';
    let _close = "}";
    let _quote = '"';
    let _escaped = '\'';
    let _raw = r#"}} ; "{" "#;
    let r#type = 1;
    let mut cmd = std::process::Command::new("git");
    scrub_git_env(&mut cmd);
    let _ = cmd.output();
    Ok(())
}
"####;
    assert_eq!(git_only(tricky), Ok(()));

    // `Self::`-qualified builder call inside a method of gate.rs.
    let gate_method = GATE_OK.replace(
        "let mut cmd = shell_command(&command);",
        "let mut cmd = Self::shell_command(&command);",
    );
    assert_eq!(
        check_process_confinement(
            &[(GIT_RS, GIT_OK), (GATE_RS, &gate_method)],
            SPAWN_ALLOWLIST
        ),
        Ok(())
    );

    // Documented limit: a command mutated after its scrub is not detected.
    let late_mutation = GIT_OK.replace(
        "scrub_git_env(&mut cmd);",
        "scrub_git_env(&mut cmd);\n    cmd.env(\"GIT_DIR\", \"/elsewhere\");",
    );
    assert_eq!(git_only(&late_mutation), Ok(()));
}

#[test]
fn guard_2_negative_fixtures_catch_violations() {
    let expect_err =
        |label: &str, files: &[(&str, &str)], policies: &[ModulePolicy], needles: &[&str]| {
            let res = check_process_confinement(files, policies);
            assert!(
                matches!(&res, Err(msg) if needles.iter().all(|n| msg.contains(n))),
                "fixture `{label}`: expected an error mentioning {needles:?}, got {res:?}"
            );
        };
    let git_fixture = |label: &str, src: &str, needles: &[&str]| {
        expect_err(label, &[(GIT_RS, src)], GIT_ONLY, needles);
    };
    let gate_fixture = |label: &str, gate_src: &str, needles: &[&str]| {
        expect_err(
            label,
            &[(GIT_RS, GIT_OK), (GATE_RS, gate_src)],
            SPAWN_ALLOWLIST,
            needles,
        );
    };
    let other_fixture = |label: &str, src: &str, needles: &[&str]| {
        expect_err(
            label,
            &[(GIT_RS, GIT_OK), (OTHER_RS, src)],
            GIT_ONLY,
            needles,
        );
    };
    let immediate = [GIT_RS, "immediately", "scrub_git_env"];

    // ---- Rule (b): scrub right after the `let mut` binding -------------------------------
    git_fixture(
        "exec before scrub",
        "pub fn bad() {\n    let mut cmd = Command::new(\"git\");\n    let _ = cmd.output();\n    scrub_git_env(&mut cmd);\n}\n",
        &immediate,
    );
    git_fixture(
        "two commands, one scrub",
        "pub fn bad() {\n    let mut a = Command::new(\"git\");\n    scrub_git_env(&mut a);\n    let _ = a.output();\n    let mut b = Command::new(\"git\");\n    let _ = b.output();\n}\n",
        &immediate,
    );
    git_fixture(
        "both constructed, scrubbed later",
        "pub fn bad() {\n    let mut a = Command::new(\"git\");\n    let mut b = Command::new(\"git\");\n    scrub_git_env(&mut a);\n    scrub_git_env(&mut b);\n}\n",
        &immediate,
    );
    git_fixture(
        "scrub identifier only in string, raw string and comments",
        r##"
pub fn bad() {
    let mut cmd = Command::new("git");
    let _ = "scrub_git_env(&mut cmd);";
    let _ = r#"scrub_git_env(&mut cmd);"#;
    // scrub_git_env(&mut cmd);
    /* scrub_git_env(&mut cmd); */
    let _ = cmd.output();
}
"##,
        &immediate,
    );
    git_fixture(
        "scrub belongs to another function",
        "pub fn bad() {\n    let mut cmd = Command::new(\"git\");\n}\npub fn other() {\n    scrub_git_env(&mut cmd);\n}\n",
        &immediate,
    );
    git_fixture(
        "scrub before construction",
        "pub fn wrong_order() {\n    scrub_git_env(&mut cmd);\n    let mut cmd = Command::new(\"git\");\n    let _ = cmd.output();\n}\n",
        &immediate,
    );
    git_fixture(
        "scrub definition is not a call",
        "pub fn bad() {\n    let mut cmd = Command::new(\"git\");\n    fn scrub_git_env(cmd: &mut Command) {}\n    let _ = cmd.output();\n}\n",
        &immediate,
    );
    git_fixture(
        "conditional scrub",
        "pub fn bad(cond: bool) {\n    let mut cmd = Command::new(\"git\");\n    if cond {\n        scrub_git_env(&mut cmd);\n    }\n    let _ = cmd.output();\n}\n",
        &immediate,
    );
    git_fixture(
        "closure-deferred scrub",
        "pub fn bad() {\n    let mut cmd = Command::new(\"git\");\n    let defer = || scrub_git_env(&mut cmd);\n    let _ = cmd.output();\n}\n",
        &immediate,
    );
    git_fixture(
        "scrub hidden in a combinator",
        "pub fn bad(cond: bool) {\n    let mut cmd = Command::new(\"git\");\n    cond.then(|| scrub_git_env(&mut cmd));\n    let _ = cmd.output();\n}\n",
        &immediate,
    );
    git_fixture(
        "scrub applied to another command",
        "pub fn bad() {\n    let mut other = Command::new(\"git\");\n    scrub_git_env(&mut other);\n    let mut cmd = Command::new(\"git\");\n    scrub_git_env(&mut other);\n    let _ = cmd.output();\n}\n",
        &immediate,
    );
    git_fixture(
        "command not bound with let mut",
        "pub fn bad() {\n    let _ = Command::new(\"git\").arg(\"status\").output();\n}\n",
        &immediate,
    );
    git_fixture(
        "type-annotated binding",
        "pub fn bad() {\n    let mut cmd: Command = Command::new(\"git\");\n    scrub_git_env(&mut cmd);\n}\n",
        &immediate,
    );
    git_fixture(
        "command outside any function",
        "const _: () = { let _ = Command::new(\"git\"); };\n",
        &immediate,
    );
    git_fixture(
        "braces in literals do not hide the unscrubbed command that follows",
        r####"
pub fn fine() {
    let _open = '{';
    let _close = "}";
    let _raw = r#"}}};"#;
    let mut cmd = Command::new("git");
    scrub_git_env(&mut cmd);
    let _ = cmd.output();
}
pub fn other() {
    let mut cmd = Command::new("git");
    let _ = cmd.output();
}
"####,
        &immediate,
    );

    // ---- Rule (a): allowlist, aliases, returned commands --------------------------------
    other_fixture(
        "Command::new(GIT) outside the allowlist",
        "const GIT: &str = \"git\";\npub fn rogue() { let _ = std::process::Command::new(GIT); }\n",
        &[OTHER_RS, "allowlist"],
    );
    other_fixture(
        "whitespace, trailing comma and computed name outside the allowlist",
        "pub fn rogue() {\n    let _ = Command :: new (\n        \"git\".to_string() ,\n    );\n}\n",
        &[OTHER_RS, "allowlist"],
    );
    other_fixture(
        "alias import outside the allowlist",
        "use std::process::Command as Proc;\npub fn rogue() { let _ = Proc::new(\"git\"); }\n",
        &[OTHER_RS, "alias"],
    );
    other_fixture(
        "grouped alias import outside the allowlist",
        "use std::process::{self, Command as Proc, Stdio};\n",
        &[OTHER_RS, "alias"],
    );
    git_fixture(
        "alias import inside the allowlist",
        "use std::process::Command as Proc;\npub fn run() { let mut c = Proc::new(\"git\"); scrub_git_env(&mut c); }\n",
        &[GIT_RS, "alias"],
    );
    other_fixture(
        "function returning Command in a non-allowlisted module",
        "pub fn leak() -> std::process::Command { make() }\n",
        &[OTHER_RS, "`fn leak`", "allowlisted builder"],
    );
    git_fixture(
        "generic builder in git.rs, called with a turbofish",
        r#"
fn build<T>() -> Command {
    let mut cmd = Command::new("git");
    scrub_git_env(&mut cmd);
    cmd
}
pub fn run() {
    let mut cmd = build::<u8>();
    let _ = cmd.output();
}
"#,
        &[GIT_RS, "`fn build`", "allowlisted builder"],
    );
    git_fixture(
        "builder wrapped in Result in git.rs",
        "fn make() -> Result<Command> {\n    let mut cmd = Command::new(\"git\");\n    scrub_git_env(&mut cmd);\n    Ok(cmd)\n}\n",
        &[GIT_RS, "`fn make`"],
    );
    git_fixture(
        "gate's builder name is not allowlisted in git.rs",
        "fn shell_command(c: &str) -> Command {\n    let mut cmd = Command::new(\"sh\");\n    scrub_git_env(&mut cmd);\n    cmd\n}\n",
        &[GIT_RS, "`fn shell_command`"],
    );
    expect_err(
        "stale allowlist",
        &[(OTHER_RS, "pub fn nothing() {}\n")],
        GIT_ONLY,
        &[GIT_RS, "not found"],
    );

    // ---- gate.rs: only the named shell builders, only with `sh` / `cmd` ------------------
    gate_fixture(
        "scrubbed git command inside the shell builder",
        &GATE_OK.replace("Command::new(\"sh\")", "Command::new(\"git\")"),
        &[GATE_RS, "found `\"git\"`"],
    );
    gate_fixture(
        "program passed through a const in the shell builder",
        &GATE_OK.replace("Command::new(\"sh\")", "Command::new(SHELL)"),
        &[GATE_RS, "found `SHELL`"],
    );
    gate_fixture(
        "scrubbed git command in a non-builder gate function",
        &format!(
            "{GATE_OK}\npub fn sneaky(repo: &Path) {{\n    let mut cmd = Command::new(\"git\");\n    scrub_git_env(&mut cmd);\n    let _ = cmd.output();\n}}\n"
        ),
        &[GATE_RS, "only allowed inside the allowlisted builder"],
    );
    gate_fixture(
        "Command::new(\"sh\") in a non-builder gate function",
        &format!(
            "{GATE_OK}\npub fn other_shell() {{\n    let mut cmd = Command::new(\"sh\");\n    scrub_git_env(&mut cmd);\n}}\n"
        ),
        &[GATE_RS, "only allowed inside the allowlisted builder"],
    );
    gate_fixture(
        "second function returning Command in gate.rs",
        &format!("{GATE_OK}\nfn other_builder() -> Command {{\n    shell_command(\"x\")\n}}\n"),
        &[GATE_RS, "`fn other_builder`", "allowlisted builder"],
    );
    gate_fixture(
        "public shell builder",
        &GATE_OK.replace("fn shell_command(command: &str) -> Command {\n    let mut cmd = Command::new(\"sh\")", "pub fn shell_command(command: &str) -> Command {\n    let mut cmd = Command::new(\"sh\")"),
        &[GATE_RS, "`fn shell_command`", "private"],
    );
    gate_fixture(
        "builder that also executes",
        &GATE_OK.replace(
            "cmd.arg(\"-c\").arg(command);",
            "cmd.arg(\"-c\").arg(command);\n    let _ = cmd.output();",
        ),
        &[GATE_RS, "never execute"],
    );
    gate_fixture(
        "builder passed by bare reference",
        &format!(
            "{GATE_OK}\npub fn laundered(maybe: Option<Command>) {{\n    let mut cmd = maybe.unwrap_or_else(shell_command);\n    scrub_git_env(&mut cmd);\n}}\n"
        ),
        &[GATE_RS, "builder `shell_command`", "immediately"],
    );
    gate_fixture(
        "builder passed by bare reference with a turbofish",
        &format!(
            "{GATE_OK}\npub fn laundered() {{\n    let build = pick(shell_command::<u8>);\n}}\n"
        ),
        &[GATE_RS, "builder `shell_command`", "immediately"],
    );
    gate_fixture(
        "builder call without scrub",
        &GATE_OK.replace("    crate::git::scrub_git_env(&mut cmd);\n", ""),
        &[GATE_RS, "builder `shell_command`", "immediately"],
    );
    gate_fixture(
        "builder call chained instead of bound",
        &GATE_OK.replace(
            "let mut cmd = shell_command(&command);",
            "let mut cmd = other().then(shell_command(&command));",
        ),
        &[GATE_RS, "builder `shell_command`", "immediately"],
    );
}

#[test]
fn guard_2_masking_blanks_literals_and_comments() {
    let masked = mask_rust_source(
        "let a = \"x}\"; // y {\nlet b = '{'; let c = '\\''; let d: &'static str = r#\"} \"{\"#; /* { /* } */ } */ let e = b\"}\"; let f = '\u{e9}';\nfn g<'a>() {}\n",
    );
    assert!(!masked.contains("x}"), "{masked}");
    assert_eq!(masked.matches('{').count(), 1, "{masked}");
    assert_eq!(masked.matches('}').count(), 1, "{masked}");
    assert!(
        masked.contains("&'static str"),
        "lifetimes survive: {masked}"
    );
    assert!(masked.contains("fn g<'a>()"), "lifetimes survive: {masked}");
    assert_eq!(masked.matches('\n').count(), 3, "newlines preserved");
}

#[test]
fn guard_4_self_board_hygiene_enforced() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    match check_self_board(&repo_root) {
        Ok(SelfBoardOutcome::Verified) => {}
        Ok(SelfBoardOutcome::SkippedNoGitMetadata) => eprintln!(
            "skipping guard_4_self_board_hygiene_enforced: no `.git` under {} (not a Git checkout)",
            repo_root.display()
        ),
        Err(msg) => panic!("{msg}"),
    }
}

#[test]
fn guard_4_skips_only_without_git_metadata_and_propagates_real_failures() {
    // `crates/core` has no `.git` of its own: the one legitimate skip.
    let no_git = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        check_self_board(no_git),
        Ok(SelfBoardOutcome::SkippedNoGitMetadata)
    );

    // `.git` present (a gitfile, like a linked worktree) but unusable: must fail, not skip.
    let broken = TempDir::new("broken-git");
    assert!(fs::write(broken.0.join(".delivery.toml"), "").is_ok());
    assert!(fs::write(broken.0.join(".git"), "gitdir: ./does-not-exist\n").is_ok());
    let res = check_self_board(&broken.0);
    assert!(
        matches!(&res, Err(msg) if msg.contains("self-board hygiene violation") && msg.contains("git")),
        "a broken `.git` must propagate the git failure, got {res:?}"
    );

    // `.git` present but no config: also a failure.
    let no_config = TempDir::new("no-config");
    assert!(fs::write(no_config.0.join(".git"), "gitdir: ./does-not-exist\n").is_ok());
    let res = check_self_board(&no_config.0);
    assert!(
        matches!(&res, Err(msg) if msg.contains(".delivery.toml")),
        "missing config under an existing `.git` must fail, got {res:?}"
    );
}

#[test]
fn guard_4_negative_fixtures_catch_cycles_and_parse_errors() {
    let cycle_board = Board {
        items: vec![WorkItem {
            meta: WorkItemMeta {
                id: "LOOP-1".to_string(),
                title: "Loop".to_string(),
                priority: Priority::P0,
                rank: 0,
                lane: "core".to_string(),
                depends_on: vec!["LOOP-1".to_string()],
                source: Vec::new(),
            },
            body: String::new(),
            path: PathBuf::from("docs/work-items/LOOP-1.md"),
            state: WorkItemState::Blocked,
            unmet_dependencies: vec!["LOOP-1".to_string()],
        }],
        delivered: Vec::new(),
        cycles: vec![vec!["LOOP-1".to_string()]],
    };
    let res = check_board_hygiene(Ok(cycle_board));
    assert!(
        matches!(&res, Err(msg) if msg.contains("docs/work-items") && msg.contains("cycle") && msg.contains("AGENTS.md")),
        "expected cycle to be caught, got {res:?}"
    );

    let parse_err: kalibr_core::error::Result<Board> = Err(Error::InvalidWorkItem {
        path: PathBuf::from("docs/work-items/BAD.md"),
        message: "missing frontmatter".to_string(),
    });
    let res = check_board_hygiene(parse_err);
    assert!(
        matches!(&res, Err(msg) if msg.contains("BAD.md") && msg.contains("AGENTS.md")),
        "expected parse error to be caught, got {res:?}"
    );
}
