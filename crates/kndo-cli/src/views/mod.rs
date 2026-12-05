//! Surco `Doc` builders and multi-surface renderer (`text`, `markdown`, `html`).

pub mod check;
pub mod finding;
pub mod fix;
pub mod graph;
pub mod health;
pub mod help;
pub mod misc;

use kndo::{Finding, LineSpan, Subject, Workspace};
use surco_cli::{ColorWhen, Terminal, TerminalEnv};
use surco_core::components::{Column, Gist, Holds};
use surco_core::width::cell_width;
use surco_core::{Doc, Glyphs, InAscii, Look, Surface};
use surco_markdown::Markdown;
use surco_web::Html;

/// Non-JSON Surco output surfaces supported by `kndo-cli`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocSurface {
    Text,
    Markdown,
    Html,
}

/// Render a Surco `Doc` to the requested surface, enforcing ASCII folding on
/// caller-provided strings when the terminal look uses [`Glyphs::Ascii`].
pub fn render_doc(doc: &Doc, surface: DocSurface, color: ColorWhen, title: &str) -> String {
    match surface {
        DocSurface::Text => {
            let look = terminal_look(color);
            let term = Terminal::on(look);
            if look.glyphs == Glyphs::Ascii {
                term.draw(&doc.in_ascii())
            } else {
                term.draw(doc)
            }
        }
        DocSurface::Markdown => Markdown::new().draw(doc),
        DocSurface::Html => Html::new().with_title(title).draw(doc),
    }
}

/// The glyphs a page is drawn in on `surface`: the terminal's, ASCII where
/// its environment names no UTF-8 locale, and Unicode everywhere else. A
/// view that draws a figure into a cell's text draws it in these, since
/// folding to ASCII after the fact has no form for a bar's eighths.
pub fn glyphs(surface: DocSurface, color: ColorWhen) -> Glyphs {
    match surface {
        DocSurface::Text => terminal_look(color).glyphs,
        DocSurface::Markdown | DocSurface::Html => Glyphs::Unicode,
    }
}

fn terminal_look(color: ColorWhen) -> Look {
    let env = TerminalEnv::detect();
    env.look(env.is_stdout_tty(), None, color)
}

/// A column headed `title` and never narrower than it: Surco sizes a
/// `Words` column to its widest value alone, and cuts a longer title.
pub fn titled_column(title: &str, holds: Holds) -> Column {
    Column::new(title, holds).with_min_width(cell_width(title))
}

/// `text` on a row of its own, hanging under the block above, as written:
/// no period added, none taken away.
pub fn one_row(text: String) -> Gist {
    Gist {
        said: text,
        on_one_row: true,
    }
}

/// Derive a human-friendly workspace label for headlines.
pub fn workspace_name(ws: &Workspace) -> String {
    if let Some(u) = ws
        .graph()
        .units
        .iter()
        .find(|u| u.root_dir.as_str().is_empty() && u.name != "root")
    {
        return u.name.to_string();
    }
    if let [unit] = ws.graph().units.as_slice()
        && unit.name != "root"
    {
        return unit.name.to_string();
    }
    if let Some(root) = ws.root_dir()
        && let Some(name) = root
            .canonicalize()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    {
        return name;
    }
    "project".to_string()
}

/// Format cache hit/miss telemetry for headline edges.
pub fn cache_label(ws: &Workspace, no_cache: bool) -> String {
    if no_cache {
        return "no-cache".to_string();
    }
    let cs = &ws.graph().cache_stats;
    if cs.hits > 0 && cs.misses == 0 {
        "warm".to_string()
    } else if cs.hits > 0 {
        format!("{}/{} warm", cs.hits, cs.hits + cs.misses)
    } else {
        "cold".to_string()
    }
}

/// Simple pluralizer handling irregular English nouns (`1 fix` / `2 fixes`, `1 safe fix` / `2 safe fixes`, `1 match` / `2 matches`).
pub fn counted(n: usize, singular: &str) -> String {
    if n == 1 {
        return format!("1 {singular}");
    }
    if let Some(stem) = singular.strip_suffix("dependency") {
        return format!("{n} {stem}dependencies");
    }
    if singular.ends_with("fix") || singular.ends_with("match") {
        return format!("{n} {singular}es");
    }
    format!("{n} {singular}s")
}

/// Label a finding by its check, plus the pack rule ID (`metric/max-params`) when a rule raised it.
pub fn finding_label(f: &Finding) -> String {
    match &f.rule_id {
        Some(rid) => format!("{}/{rid}", f.check.as_str()),
        None => f.check.as_str().to_string(),
    }
}

/// Format a `Subject` concisely for `FindingRow` / `Table` rows.
pub fn format_subject_short(subject: &Subject, lines: Option<LineSpan>) -> String {
    match subject {
        Subject::File { path } => path.to_string(),
        Subject::Symbol {
            path, owner, name, ..
        } => {
            // The overload index (`nth`) names nothing a reader can see; the
            // line tells two overloads apart.
            let sym = match owner {
                Some(o) => format!("{o}.{name}"),
                None => name.to_string(),
            };
            match lines {
                Some(l) => format!("{path} › {sym}:{}", l.start),
                None => format!("{path} › {sym}"),
            }
        }
        Subject::Dependency { unit, package } => format!("{unit} › {package}"),
        Subject::Import { path, specifier } => match lines {
            Some(l) => format!("{path} › {specifier}:{}", l.start),
            None => format!("{path} › {specifier}"),
        },
        Subject::Cycle { files } => format_cycle_chain(files),
        Subject::Unit { .. } | Subject::Dir { .. } | Subject::Repo => subject.render(),
    }
}

/// Format a cycle chain concisely (collapsing shared directory prefix for tail items).
pub fn format_cycle_chain(files: &[kndo::ProjectPath]) -> String {
    let Some((first, rest)) = files.split_first() else {
        return String::new();
    };
    if rest.is_empty() {
        return first.to_string();
    }
    let first_dir = first.dir();
    let mut parts = vec![first.to_string()];
    for p in rest {
        if !first_dir.is_empty() && p.dir() == first_dir {
            let rel = p
                .as_str()
                .strip_prefix(first_dir)
                .unwrap_or(p.as_str())
                .trim_start_matches('/');
            parts.push(rel.to_string());
        } else {
            parts.push(p.to_string());
        }
    }
    parts.join(" ↺ ")
}
