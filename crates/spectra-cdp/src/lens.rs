//! « Lens » : rendu d'une page pour un agent IA, au plus court en jetons.
//!
//! Principes (mesurés sur Wikipédia : 948 refs / ~13 000 jetons avant) :
//! 1. Le texte est FUSIONNÉ en lignes (un paragraphe = une ligne), jamais un
//!    nœud par fragment `StaticText`.
//! 2. Seuls les éléments où l'on peut agir portent une ref `[e12 role nom]`,
//!    stable d'un snapshot à l'autre (voir `refs.rs`).
//! 3. Les liens noyés dans de la prose sont repliés en texte (ils restent
//!    atteignables par `find`), les longues listes/tables sont compressées,
//!    le pied de page est résumé en une ligne.
//! 4. Un budget de caractères dégrade le rendu par paliers au lieu de
//!    déborder : prose raccourcie, puis prose retirée, puis coupe nette.
//! 5. Une modale ouverte masque le reste de la page (bandeaux cookies…).
//! 6. Le diff compare des lignes dont les refs sont stables : il ne montre que
//!    ce qui a vraiment changé.

use crate::raw_ax::RawAxNode;
use crate::refs::PageRefs;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Défaut : compact, budgété.
    Smart,
    /// Tout, sans troncature ni repli (inspection d'une page inconnue).
    Full,
    /// Texte lisible du contenu principal (articles, docs), sans refs.
    Read,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Head,
    Ui,
    Prose,
    Row,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub indent: u8,
    pub text: String,
}

impl Line {
    pub fn render(&self) -> String {
        format!("{}{}", " ".repeat(self.indent as usize), self.text)
    }
}

#[derive(Clone, Copy, Debug)]
struct P {
    cap: usize,
    prose_len: usize,
    fold_links: bool,
    images: bool,
    list_max: usize,
    list_keep: usize,
    rows_max: usize,
    ui_max: usize,
    drop_prose: bool,
    plain: bool,
    skip_chrome: bool,
    footer_collapse: bool,
}

impl P {
    fn for_level(mode: Mode, level: u8) -> P {
        match mode {
            Mode::Full => P {
                cap: usize::MAX,
                prose_len: usize::MAX,
                fold_links: false,
                images: true,
                list_max: 60,
                list_keep: 40,
                rows_max: 60,
                ui_max: 80,
                drop_prose: false,
                plain: false,
                skip_chrome: false,
                footer_collapse: false,
            },
            Mode::Read => P {
                cap: usize::MAX,
                prose_len: usize::MAX,
                fold_links: true,
                images: false,
                list_max: usize::MAX,
                list_keep: usize::MAX,
                rows_max: usize::MAX,
                ui_max: usize::MAX,
                drop_prose: false,
                plain: true,
                skip_chrome: true,
                footer_collapse: false,
            },
            Mode::Smart => P {
                cap: if level == 0 { 160 } else { 80 },
                prose_len: if level == 0 { 160 } else { 100 },
                fold_links: true,
                images: false,
                list_max: 12,
                list_keep: 8,
                rows_max: 12,
                ui_max: 14,
                drop_prose: level >= 2,
                plain: false,
                skip_chrome: false,
                footer_collapse: true,
            },
        }
    }
}

enum Piece {
    Text(String),
    Ui { text: String, is_link: bool, name: String },
}

struct Ctx<'a> {
    by_id: &'a HashMap<&'a str, &'a RawAxNode>,
    refs: &'a mut PageRefs,
    p: P,
    out: Vec<Line>,
    run: Vec<Piece>,
    prefix: String,
    indent: u8,
    dry: bool,
    folded: bool,
}

const UI_ROLES: &[&str] = &[
    "button", "link", "textbox", "searchbox", "checkbox", "radio", "combobox", "listbox", "menuitem",
    "menuitemcheckbox", "menuitemradio", "tab", "switch", "slider", "spinbutton", "treeitem", "option",
    "date", "datetime", "inputtime", "colorwell",
];

const INLINE_ROLES: &[&str] = &[
    "generic", "strong", "emphasis", "mark", "code", "time", "Abbr", "subscript", "superscript", "deletion",
    "insertion", "LabelText", "label", "RootWebArea", "WebArea", "none", "presentation",
    "InlineTextBox",
];

fn is_ui(role: &str) -> bool {
    UI_ROLES.contains(&role)
}

fn landmark_tag(role: &str) -> Option<&'static str> {
    Some(match role {
        "navigation" => "nav",
        "banner" => "header",
        "main" => "main",
        "contentinfo" => "footer",
        "complementary" => "aside",
        "search" => "search",
        "form" => "form",
        "region" => "region",
        "dialog" => "dialog",
        "alertdialog" => "dialog!",
        "toolbar" => "toolbar",
        "tabpanel" => "tabpanel",
        "alert" => "alert",
        "status" => "status",
        _ => return None,
    })
}

fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for ch in s.chars() {
        let ch = if ch == '\u{a0}' || ch == '\u{200b}' || ch == '\n' || ch == '\t' || ch == '\r' { ' ' } else { ch };
        if ch == ' ' {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_string()
}

fn truncate(s: &str, max: usize) -> String {
    if max == usize::MAX || s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    let rest = s.chars().count() - max;
    format!("{}…(+{rest})", cut.trim_end())
}

impl<'a> Ctx<'a> {
    fn children_of(&self, n: &RawAxNode) -> Vec<&'a RawAxNode> {
        let by_id = self.by_id;
        n.child_ids.iter().filter_map(|c| by_id.get(c.as_str()).copied()).collect()
    }

    fn children(&mut self, n: &RawAxNode) {
        for c in self.children_of(n) {
            self.walk(c);
        }
    }

    /// Texte brut d'un sous-arbre (noms des `StaticText`, alt des images).
    fn text_of(&self, n: &RawAxNode, out: &mut String, depth: u8) {
        if depth > 12 || out.len() > 400 {
            return;
        }
        match n.role.as_str() {
            "StaticText" => {
                out.push_str(&n.name);
                return;
            }
            "image" | "img" => {
                out.push_str(&n.name);
                out.push(' ');
                return;
            }
            "InlineTextBox" => return,
            _ => {}
        }
        for c in self.children_of(n) {
            self.text_of(c, out, depth + 1);
        }
    }

    fn capture<F: FnOnce(&mut Self)>(&mut self, f: F) -> Vec<Line> {
        let saved_out = std::mem::take(&mut self.out);
        let saved_run = std::mem::take(&mut self.run);
        let saved_prefix = std::mem::take(&mut self.prefix);
        f(self);
        self.flush();
        let got = std::mem::replace(&mut self.out, saved_out);
        self.run = saved_run;
        self.prefix = saved_prefix;
        got
    }

    fn push_text(&mut self, s: &str) {
        let t = clean(s);
        if !t.is_empty() {
            self.run.push(Piece::Text(t));
        }
    }

    fn flush(&mut self) {
        if self.run.is_empty() {
            return;
        }
        let run = std::mem::take(&mut self.run);
        let prefix = std::mem::take(&mut self.prefix);
        if let Some(line) = self.format_run(run, &prefix, Kind::Prose) {
            self.out.push(line);
        }
    }

    fn format_run(&mut self, run: Vec<Piece>, prefix: &str, base: Kind) -> Option<Line> {
        let p = self.p;
        let text_len: usize = run
            .iter()
            .map(|x| match x {
                Piece::Text(t) => t.chars().count(),
                Piece::Ui { name, is_link: true, .. } => name.chars().count(),
                _ => 0,
            })
            .sum();
        let fold = p.fold_links && text_len > p.prose_len;
        let mut ui_seen = 0usize;
        let mut ui_dropped = 0usize;
        let mut has_ui = false;
        let mut s = String::new();
        let n_pieces = run.len();
        for piece in run {
            let (chunk, is_text) = match piece {
                Piece::Text(t) => (truncate(&t, if n_pieces > 1 { p.cap.min(120) } else { p.cap }), true),
                Piece::Ui { name, is_link: true, .. } if fold => {
                    self.folded = true;
                    (name, true)
                }
                Piece::Ui { text, .. } => {
                    ui_seen += 1;
                    if ui_seen > p.ui_max {
                        ui_dropped += 1;
                        continue;
                    }
                    has_ui = true;
                    (text, false)
                }
            };
            if chunk.is_empty() {
                continue;
            }
            let _ = is_text;
            let no_space_before = chunk.starts_with(|c: char| ",.;:)]»!?%…".contains(c));
            let no_space_after_prev = s.ends_with(|c: char| "([«".contains(c));
            if !s.is_empty() && !no_space_before && !no_space_after_prev {
                s.push(' ');
            }
            s.push_str(&chunk);
        }
        if ui_dropped > 0 {
            s.push_str(&format!(" …+{ui_dropped}"));
        }
        let s = clean(&s);
        if s.is_empty() {
            return None;
        }
        let s = if !has_ui { truncate(&s, p.cap) } else { s };
        let kind = if has_ui {
            Kind::Ui
        } else if prefix.starts_with('#') {
            Kind::Head
        } else {
            base
        };
        Some(Line { kind, indent: self.indent, text: format!("{prefix}{s}") })
    }

    fn ui(&mut self, n: &RawAxNode) {
        let role = n.role.as_str();
        let mut name = clean(&n.name);
        if name.is_empty() {
            let mut t = String::new();
            self.text_of(n, &mut t, 0);
            name = clean(&t);
        }
        if self.p.plain {
            self.push_text(&name);
            return;
        }
        let Some(bid) = n.backend_dom_node_id else {
            self.push_text(&name);
            return;
        };
        let r = if self.dry { "e?".to_string() } else { self.refs.ref_for(bid) };
        let mut text = format!("[{r} {role}");
        let shown = truncate(&name, 70);
        if !shown.is_empty() {
            text.push(' ');
            text.push_str(&shown);
        }
        if matches!(role, "listbox" | "combobox") {
            let mut opts = Vec::new();
            self.collect_options(n, &mut opts, 0);
            if !opts.is_empty() {
                let total = opts.len();
                let mut shown_opts: Vec<String> = opts.iter().take(8).map(|o| truncate(o, 30)).collect();
                if total > 8 {
                    shown_opts.push(format!("…+{}", total - 8));
                }
                text.push_str(&format!(" opts:{}", shown_opts.join("|")));
            }
        }
        let value = clean(&n.value);
        if !value.is_empty() && matches!(role, "textbox" | "searchbox" | "combobox" | "slider" | "spinbutton" | "listbox" | "date" | "datetime" | "inputtime" | "colorwell") {
            text.push_str(&format!(" =\"{}\"", truncate(&value, 40)));
        }
        if !n.state_flags.is_empty() {
            text.push_str(&format!(" {{{}}}", n.state_flags.join(",")));
        }
        text.push(']');
        self.run.push(Piece::Ui { text, is_link: role == "link", name });
    }

    fn collect_options(&self, n: &RawAxNode, out: &mut Vec<String>, depth: u8) {
        if depth > 6 || out.len() > 60 {
            return;
        }
        for c in self.children_of(n) {
            if c.role == "option" {
                let nm = clean(&c.name);
                if !nm.is_empty() {
                    out.push(nm);
                }
            } else {
                self.collect_options(c, out, depth + 1);
            }
        }
    }

    fn compress(&self, items: Vec<Vec<Line>>, max: usize, keep: usize, noun: &str, indent: u8) -> Vec<Line> {
        if items.len() <= max {
            return items.into_iter().flatten().collect();
        }
        let tail = 2usize.min(items.len());
        let hidden = items.len() - keep - tail;
        let mut out = Vec::new();
        let n = items.len();
        for (i, it) in items.into_iter().enumerate() {
            if i < keep || i >= n - tail {
                out.extend(it);
            } else if i == keep {
                out.push(Line { kind: Kind::Prose, indent, text: format!("… +{hidden} {noun} (find pour cibler)") });
            }
        }
        out
    }

    fn walk(&mut self, n: &RawAxNode) {
        let role = n.role.as_str();
        if n.ignored || role == "InlineTextBox" || role == "none" || role == "presentation" {
            self.children(n);
            return;
        }
        match role {
            "StaticText" => {
                let t = n.name.clone();
                self.push_text(&t);
            }
            "LineBreak" => {}
            "ListMarker" | "separator" | "tooltip" => {}
            "image" | "img" => {
                if self.p.images {
                    let nm = clean(&n.name);
                    if !nm.is_empty() {
                        self.run.push(Piece::Text(format!("[img {nm}]")));
                    }
                }
            }
            r if is_ui(r) => {
                // un lien/bouton qui contient des blocs (carte cliquable) reste une seule ref
                self.ui(n);
            }
            r if INLINE_ROLES.contains(&r) => self.children(n),
            "heading" => {
                self.flush();
                let lvl = n.level.clamp(1, 6) as usize;
                self.prefix = format!("{} ", "#".repeat(lvl));
                self.children(n);
                self.flush();
            }
            "list" | "DescriptionList" => self.list(n),
            "listitem" | "term" | "definition" => {
                self.flush();
                self.prefix = "- ".to_string();
                self.children(n);
                self.flush();
                self.prefix.clear();
            }
            "table" | "grid" | "treegrid" => self.table(n),
            "row" => self.row(n),
            r if landmark_tag(r).is_some() => self.landmark(n, landmark_tag(r).unwrap()),
            "Iframe" => self.iframe(n),
            crate::frames::FOREIGN => {
                self.flush();
                if !self.dry && !self.p.skip_chrome {
                    self.out.push(Line { kind: Kind::Head, indent: self.indent, text: format!("<iframe {} : autre site, contenu non lu>", truncate(&n.name, 80)) });
                }
            }
            "group" | "article" | "figure" | "blockquote" | "paragraph" | "caption" | "figcaption" => {
                self.flush();
                let nm = clean(&n.name);
                let nm = nm.trim_start_matches(|c: char| !c.is_alphanumeric()).to_string();
                if role == "group" && !nm.is_empty() && !self.dry {
                    self.out.push(Line { kind: Kind::Head, indent: self.indent, text: format!("({})", truncate(&nm, 60)) });
                }
                self.children(n);
                self.flush();
            }
            _ => {
                self.flush();
                self.children(n);
                self.flush();
            }
        }
    }

    fn list(&mut self, n: &RawAxNode) {
        self.flush();
        let indent = self.indent;
        let items: Vec<&RawAxNode> = self.children_of(n);
        let mut groups: Vec<Vec<Line>> = Vec::new();
        let nested = n.parent_id.as_deref().and_then(|p| self.by_id.get(p)).map_or(false, |p| p.role == "listitem");
        if nested {
            self.indent = (self.indent + 1).min(3);
        }
        for it in items {
            let lines = self.capture(|s| s.walk(it));
            if !lines.is_empty() {
                groups.push(lines);
            }
        }
        self.indent = indent;
        // menus, groupes de radios : N éléments tenant sur une ligne chacun avec une
        // action → une seule ligne (économise le préfixe et le saut de ligne de chacun)
        if groups.len() >= 3
            && groups.iter().all(|g| g.len() == 1 && g[0].kind == Kind::Ui && g[0].text.starts_with("- ") && g[0].indent == groups[0][0].indent)
        {
            let n = groups.len();
            let keep = self.p.ui_max.min(n);
            let mut text = String::from("- ");
            text.push_str(
                &groups.iter().take(keep).map(|g| g[0].text.trim_start_matches("- ").to_string()).collect::<Vec<_>>().join(" "),
            );
            if n > keep {
                text.push_str(&format!(" …+{} (find)", n - keep));
            }
            let ind = groups[0][0].indent;
            self.out.push(Line { kind: Kind::Ui, indent: ind, text });
            return;
        }
        let lines = self.compress(groups, self.p.list_max, self.p.list_keep, "éléments", indent);
        self.out.extend(lines);
    }

    fn row(&mut self, n: &RawAxNode) {
        self.flush();
        let cells = self.children_of(n);
        let mut run: Vec<Piece> = Vec::new();
        for (i, c) in cells.iter().enumerate() {
            let saved = std::mem::take(&mut self.run);
            if matches!(c.role.as_str(), "cell" | "gridcell" | "columnheader" | "rowheader") {
                self.children(c);
            } else {
                self.walk(c);
            }
            let cell = std::mem::replace(&mut self.run, saved);
            if cell.is_empty() && i > 0 {
                continue;
            }
            if i > 0 && !run.is_empty() {
                run.push(Piece::Text("|".into()));
            }
            run.extend(cell);
        }
        if let Some(line) = self.format_run(run, "", Kind::Row) {
            let kind = if line.kind == Kind::Ui { Kind::Ui } else { Kind::Row };
            self.out.push(Line { kind, ..line });
        }
    }

    fn table(&mut self, n: &RawAxNode) {
        self.flush();
        let indent = self.indent;
        let mut rows: Vec<Vec<Line>> = Vec::new();
        let mut stack: Vec<&RawAxNode> = self.children_of(n).into_iter().rev().collect();
        while let Some(c) = stack.pop() {
            match c.role.as_str() {
                "row" => {
                    let lines = self.capture(|s| s.row(c));
                    if !lines.is_empty() {
                        rows.push(lines);
                    }
                }
                "rowgroup" => {
                    for g in self.children_of(c).into_iter().rev() {
                        stack.push(g);
                    }
                }
                _ => {
                    let lines = self.capture(|s| s.walk(c));
                    if !lines.is_empty() {
                        rows.push(lines);
                    }
                }
            }
        }
        let lines = self.compress(rows, self.p.rows_max, (self.p.rows_max.saturating_mul(2) / 3).max(1), "lignes", indent);
        self.out.extend(lines);
    }

    /// Contenu d'un cadre, sous une ligne qui le situe ; rien si le cadre n'a rien à montrer.
    fn iframe(&mut self, n: &RawAxNode) {
        self.flush();
        let old = self.indent;
        if !self.p.skip_chrome {
            self.indent = (old + 1).min(3);
        }
        let lines = self.capture(|s| {
            s.children(n);
            s.flush();
        });
        self.indent = old;
        if lines.is_empty() {
            return;
        }
        if !self.p.skip_chrome {
            self.out.push(Line { kind: Kind::Head, indent: old, text: format!("<iframe {}>", truncate(&clean(&n.name), 50)).replace(" >", ">") });
        }
        self.out.extend(lines);
    }

    fn landmark(&mut self, n: &RawAxNode, tag: &str) {
        self.flush();
        let nm = clean(&n.name);
        // `region` sans nom : simple conteneur, pas d'en-tête.
        if tag == "region" && nm.is_empty() {
            self.children(n);
            self.flush();
            return;
        }
        if self.p.skip_chrome && matches!(tag, "nav" | "header" | "footer" | "aside" | "search" | "toolbar") {
            return;
        }
        if self.p.footer_collapse && tag == "footer" {
            let was_dry = self.dry;
            self.dry = true;
            let lines = self.capture(|s| s.children(n));
            self.dry = was_dry;
            let links = lines.iter().filter(|l| l.kind == Kind::Ui).count();
            self.out.push(Line {
                kind: Kind::Head,
                indent: self.indent,
                text: format!("<footer: {} lignes, {links} avec actions — mode=full pour voir>", lines.len()),
            });
            return;
        }
        if !self.p.skip_chrome {
            let head = if nm.is_empty() { format!("<{tag}>") } else { format!("<{tag} {}>", truncate(&nm, 50)) };
            self.out.push(Line { kind: Kind::Head, indent: self.indent, text: head });
        }
        let old = self.indent;
        if !self.p.skip_chrome {
            self.indent = (self.indent + 1).min(3);
        }
        self.children(n);
        self.flush();
        self.indent = old;
    }
}

pub struct Rendered {
    pub lines: Vec<Line>,
    pub folded_links: bool,
}

fn index<'a>(nodes: &'a [RawAxNode]) -> HashMap<&'a str, &'a RawAxNode> {
    nodes.iter().map(|n| (n.node_id.as_str(), n)).collect()
}

/// Racine à rendre : la modale ouverte (mode Smart), `main`/`article` (mode
/// Read), sinon la racine du document.
fn pick_root<'a>(nodes: &'a [RawAxNode], by_id: &HashMap<&'a str, &'a RawAxNode>, mode: Mode, scoped: Option<i64>) -> Option<(&'a RawAxNode, bool)> {
    if let Some(b) = scoped {
        return nodes.iter().find(|n| n.backend_dom_node_id == Some(b)).map(|n| (n, false));
    }
    let root = nodes.iter().find(|n| n.parent_id.is_none()).or_else(|| nodes.first())?;
    let _ = by_id;
    match mode {
        Mode::Smart => {
            let modal = nodes.iter().rev().find(|n| {
                !n.ignored && matches!(n.role.as_str(), "dialog" | "alertdialog") && !n.child_ids.is_empty()
            });
            if let Some(m) = modal {
                return Some((m, true));
            }
        }
        Mode::Read => {
            let main = nodes
                .iter()
                .find(|n| !n.ignored && n.role == "main")
                .or_else(|| nodes.iter().find(|n| !n.ignored && n.role == "article"));
            if let Some(m) = main {
                return Some((m, false));
            }
        }
        Mode::Full => {}
    }
    Some((root, false))
}

/// Un rendu complet à un palier de dégradation donné.
pub fn render_level(nodes: &[RawAxNode], refs: &mut PageRefs, mode: Mode, level: u8, scoped: Option<i64>) -> (Rendered, bool) {
    let by_id = index(nodes);
    let p = P::for_level(mode, level);
    let Some((root, modal)) = pick_root(nodes, &by_id, mode, scoped) else {
        return (Rendered { lines: Vec::new(), folded_links: false }, false);
    };
    let mut ctx = Ctx {
        by_id: &by_id,
        refs,
        p,
        out: Vec::new(),
        run: Vec::new(),
        prefix: String::new(),
        indent: 0,
        dry: false,
        folded: false,
    };
    // Une modale ou un sous-arbre ciblé : on rend son contenu, pas son en-tête.
    if modal || scoped.is_some() {
        if is_ui(&root.role) {
            ctx.walk(root);
        } else {
            ctx.children(root);
        }
    } else {
        ctx.walk(root);
    }
    ctx.flush();
    let folded = ctx.folded;
    let mut lines = ctx.out;
    if p.drop_prose {
        lines.retain(|l| l.kind != Kind::Prose && l.kind != Kind::Row);
    }
    lines.dedup();
    (Rendered { lines, folded_links: folded }, modal)
}

pub struct Output {
    pub text: String,
    /// Lignes de référence (palier 0, sans budget) pour le diff suivant.
    pub baseline: Vec<Line>,
    pub ui_count: usize,
}

pub fn title_of(nodes: &[RawAxNode]) -> String {
    nodes
        .iter()
        .find(|n| n.parent_id.is_none())
        .map(|n| clean(&n.name))
        .unwrap_or_default()
}

/// Rendu final budgété. `max_chars` ne s'applique pas au mode Full.
pub fn render(nodes: &[RawAxNode], refs: &mut PageRefs, mode: Mode, max_chars: usize, scoped: Option<i64>) -> Output {
    // Palier 0 sert aussi de base de comparaison pour le diff.
    let mut base_refs = refs.clone();
    let (base, modal) = render_level(nodes, &mut base_refs, mode, 0, scoped);
    let baseline = base.lines.clone();
    let total = |ls: &[Line]| ls.iter().map(|l| l.text.len() + l.indent as usize + 1).sum::<usize>();

    let mut chosen = base;
    let mut chosen_refs = base_refs;
    let mut level = 0u8;
    let mut hidden = 0usize;
    if mode == Mode::Smart && total(&chosen.lines) > max_chars {
        for lv in 1..=3u8 {
            let mut r = refs.clone();
            let (cand, _) = render_level(nodes, &mut r, mode, lv, scoped);
            level = lv;
            chosen = cand;
            chosen_refs = r;
            if total(&chosen.lines) <= max_chars {
                break;
            }
        }
        if total(&chosen.lines) > max_chars {
            let mut acc = 0usize;
            let mut keep = 0usize;
            for l in &chosen.lines {
                acc += l.text.len() + l.indent as usize + 1;
                if acc > max_chars {
                    break;
                }
                keep += 1;
            }
            hidden = chosen.lines.len() - keep;
            chosen.lines.truncate(keep);
        }
    }
    *refs = chosen_refs;

    let ui_count = chosen.lines.iter().filter(|l| l.kind == Kind::Ui).count();
    let mut text = String::new();
    if modal {
        text.push_str("(modale ouverte : page derrière masquée — mode=full pour tout voir)\n");
    }
    for l in &chosen.lines {
        text.push_str(&l.render());
        text.push('\n');
    }
    if level >= 2 && hidden == 0 {
        text.push_str("(texte courant omis pour tenir le budget — read ou mode=full pour le lire)\n");
    }
    if hidden > 0 {
        text.push_str(&format!("… {hidden} lignes masquées (budget) — find \"mot\" pour cibler, read pour le texte, mode=full pour tout\n"));
    }
    if chosen.folded_links {
        text.push_str("(liens dans le texte repliés — find \"mot\" pour les atteindre)\n");
    }
    Output { text: text.trim_end().to_string(), baseline, ui_count }
}

fn first_ref(line: &str) -> Option<&str> {
    let i = line.find("[e")?;
    let rest = &line[i + 1..];
    let end = rest.find([' ', ']'])?;
    let r = &rest[..end];
    if r.len() > 1 && r[1..].chars().all(|c| c.is_ascii_digit()) {
        Some(r)
    } else {
        None
    }
}

/// Diff entre deux rendus de palier 0 : ajouts `+`, retraits `-`, changements `~`.
pub fn diff(prev: &[Line], cur: &[Line]) -> String {
    let key = |l: &Line| format!("{}|{}", l.indent, l.text);
    let prev_keys: std::collections::HashSet<String> = prev.iter().map(key).collect();
    let cur_keys: std::collections::HashSet<String> = cur.iter().map(key).collect();
    let mut added: Vec<&Line> = cur.iter().filter(|l| !prev_keys.contains(&key(l))).collect();
    let mut removed: Vec<&Line> = prev.iter().filter(|l| !cur_keys.contains(&key(l))).collect();
    if added.is_empty() && removed.is_empty() {
        return "= aucun changement".to_string();
    }
    let mut out: Vec<String> = Vec::new();
    // Changements : même première ref des deux côtés.
    let mut changed = Vec::new();
    added.retain(|a| {
        if let Some(r) = first_ref(&a.text) {
            if let Some(pos) = removed.iter().position(|x| first_ref(&x.text) == Some(r)) {
                let old = removed.remove(pos);
                changed.push((a.text.clone(), old.text.clone()));
                return false;
            }
        }
        true
    });
    for (new, old) in &changed {
        out.push(format!("~ {new}   (avant: {old})"));
    }
    for l in &removed {
        out.push(format!("- {}", l.text));
    }
    for l in &added {
        out.push(format!("+ {}", l.text));
    }
    let n = out.len();
    out.truncate(30);
    let mut s = format!("Δ +{} -{} ~{}\n{}", added.len(), removed.len(), changed.len(), out.join("\n"));
    if n > 30 {
        s.push_str(&format!("\n… +{} autres changements — snapshot pour l'état complet", n - 30));
    }
    s
}

// ───────────────────────────── find ─────────────────────────────

pub fn norm(s: &str) -> String {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'à' | 'â' | 'ä' => 'a',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

fn role_alias(tok: &str) -> Option<&'static [&'static str]> {
    Some(match tok {
        "bouton" | "button" | "btn" => &["button"],
        "lien" | "link" => &["link"],
        "champ" | "saisie" | "input" | "textbox" | "zone" => &["textbox", "searchbox", "combobox", "spinbutton", "date", "datetime", "inputtime", "colorwell"],
        "case" | "checkbox" | "cocher" => &["checkbox", "switch", "radio"],
        "onglet" | "tab" => &["tab"],
        "titre" | "heading" | "h1" | "h2" | "h3" => &["heading"],
        "menu" => &["menuitem", "menuitemcheckbox", "menuitemradio"],
        "liste" | "select" | "combobox" => &["combobox", "listbox"],
        _ => return None,
    })
}

pub struct Hit {
    pub text: String,
    pub name: String,
    pub backend: i64,
    pub role: String,
    pub ctx: String,
    pub checked: bool,
}

/// Recherche ciblée : renvoie au plus `limit` lignes `[eN role nom]  ‹contexte›`.
/// Inclut les éléments que le rendu compact replie (liens dans la prose, lignes
/// de tables masquées) et les blocs de texte contenant la requête.
pub fn find(nodes: &[RawAxNode], refs: &mut PageRefs, query: &str, limit: usize, role_filter: Option<&str>, extra_roles: &[&'static str]) -> Vec<Hit> {
    let by_id = index(nodes);
    let mut toks: Vec<String> = norm(query).split_whitespace().map(String::from).collect();
    let mut roles: Vec<&'static str> = extra_roles.to_vec();
    if let Some(rf) = role_filter {
        if let Some(r) = role_alias(&norm(rf)) {
            roles.extend(r);
        } else {
            return Vec::new();
        }
    }
    toks.retain(|t| {
        if let Some(r) = role_alias(t) {
            roles.extend(r);
            false
        } else {
            true
        }
    });
    let probe = Ctx {
        by_id: &by_id,
        refs: &mut PageRefs::default(),
        p: P::for_level(Mode::Smart, 0),
        out: Vec::new(),
        run: Vec::new(),
        prefix: String::new(),
        indent: 0,
        dry: true,
        folded: false,
    };
    let mut scored: Vec<(i32, usize, &RawAxNode, String, String)> = Vec::new();
    for (order, n) in nodes.iter().enumerate() {
        if n.ignored || n.backend_dom_node_id.is_none() {
            continue;
        }
        let role = n.role.as_str();
        let candidate = is_ui(role) || role == "heading" || matches!(role, "paragraph" | "cell" | "gridcell" | "listitem" | "StaticText" | "rowheader" | "columnheader");
        if !candidate || role == "StaticText" && n.parent_id.is_none() {
            continue;
        }
        if !roles.is_empty() && !roles.contains(&role) {
            continue;
        }
        let mut name = clean(&n.name);
        if name.is_empty() || matches!(role, "paragraph" | "cell" | "gridcell" | "listitem") {
            let mut t = String::new();
            probe.text_of(n, &mut t, 0);
            let t = clean(&t);
            if !t.is_empty() {
                name = t;
            }
        }
        let value = clean(&n.value);
        let hay = norm(&format!("{name} {value}"));
        if hay.trim().is_empty() && toks.is_empty() == false {
            continue;
        }
        let mut score = 0i32;
        let mut missing = 0;
        for t in &toks {
            if hay.contains(t.as_str()) {
                score += 2 + if hay == *t { 5 } else { 0 };
            } else {
                missing += 1;
            }
        }
        if !toks.is_empty() && missing == toks.len() {
            continue;
        }
        score -= missing as i32 * 3;
        if !roles.is_empty() {
            score += 2;
        }
        if is_ui(role) {
            score += 2; // une cible d'action prime sur un simple texte
        } else if role == "StaticText" {
            score -= 2;
        }
        if toks.is_empty() && roles.is_empty() {
            continue;
        }
        // mot entier plus pertinent que sous-chaîne
        score -= (name.chars().count() as i32 / 40).min(4);
        scored.push((score, order, n, name, value));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    // StaticText redondant avec son parent déjà retenu
    let mut seen_names = std::collections::HashSet::new();
    let mut hits = Vec::new();
    for (_, _, n, name, value) in scored {
        if hits.len() >= limit {
            break;
        }
        let ctx_pre = context_of(&by_id, &probe, n).unwrap_or_default();
        let key = format!("{}|{}|{}", n.role, name, ctx_pre);
        if !seen_names.insert(key) {
            continue;
        }
        let bid = n.backend_dom_node_id.unwrap();
        let r = refs.ref_for(bid);
        let role = if n.role == "StaticText" { "text" } else { n.role.as_str() };
        let mut t = format!("[{r} {role} {}", truncate(&name, 80));
        if !value.is_empty() && is_ui(&n.role) {
            t.push_str(&format!(" =\"{}\"", truncate(&value, 30)));
        }
        if !n.state_flags.is_empty() {
            t.push_str(&format!(" {{{}}}", n.state_flags.join(",")));
        }
        t.push(']');
        // contexte : ligne/liste/landmark/titre parent le plus proche
        if let Some(ctx) = context_of(&by_id, &probe, n) {
            t.push_str(&format!("  ‹{ctx}›"));
        }
        let ctx_s = ctx_pre.clone();
        hits.push(Hit { text: t, name: name.clone(), backend: bid, role: n.role.clone(), ctx: ctx_s, checked: n.state_flags.contains(&"checked") });
    }
    hits
}

/// Éléments actionnables dont le libellé est EXACTEMENT `label` (casse, accents et ponctuation finale
/// ignorés). « contexte > libellé » départage des homonymes ; « bouton Valider » précise la nature.
/// Une modale ouverte l'emporte sur la page qu'elle recouvre. À défaut d'élément actionnable, un titre.
pub fn exact(nodes: &[RawAxNode], label: &str, roles: &[&str]) -> Vec<Hit> {
    let by_id = index(nodes);
    let probe = Ctx {
        by_id: &by_id,
        refs: &mut PageRefs::default(),
        p: P::for_level(Mode::Smart, 0),
        out: Vec::new(),
        run: Vec::new(),
        prefix: String::new(),
        indent: 0,
        dry: true,
        folded: false,
    };
    let key = |s: &str| norm(&clean(s)).trim_end_matches([' ', '*', ':', '…', '.']).trim().to_string();
    let ancestors = |n: &RawAxNode| {
        let mut ids = std::collections::HashSet::new();
        let mut cur = n.parent_id.clone();
        while let Some(p) = cur.as_deref().and_then(|p| by_id.get(p)) {
            if !ids.insert(p.node_id.clone()) {
                break;
            }
            cur = p.parent_id.clone();
        }
        ids
    };
    let modal = pick_root(nodes, &by_id, Mode::Smart, None).filter(|(_, m)| *m).map(|(n, _)| n.node_id.clone());
    let search = |name: &str, ctx: Option<&str>, allowed: &dyn Fn(&str) -> bool| -> Vec<Hit> {
        let want = key(name);
        if want.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<(&RawAxNode, String, String)> = Vec::new();
        for n in nodes.iter().filter(|n| !n.ignored && n.backend_dom_node_id.is_some() && allowed(&n.role)) {
            let mut nm = clean(&n.name);
            if nm.is_empty() {
                probe.text_of(n, &mut nm, 0);
                nm = clean(&nm);
            }
            if key(&nm) != want {
                continue;
            }
            let c = context_of(&by_id, &probe, n).unwrap_or_default();
            if ctx.map_or(true, |x| norm(&c).contains(&norm(x))) {
                found.push((n, nm, c));
            }
        }
        // un lien qui enveloppe un bouton de même nom : une seule cible, la plus précise
        let over: std::collections::HashSet<String> = found.iter().flat_map(|(n, _, _)| ancestors(n)).collect();
        found.retain(|(n, _, _)| !over.contains(&n.node_id));
        if let Some(m) = &modal {
            if found.iter().any(|(n, _, _)| ancestors(n).contains(m)) {
                found.retain(|(n, _, _)| ancestors(n).contains(m));
            }
        }
        found
            .into_iter()
            .map(|(n, name, ctx)| Hit { text: String::new(), name, backend: n.backend_dom_node_id.unwrap_or_default(), role: n.role.clone(), ctx, checked: n.state_flags.contains(&"checked") })
            .collect()
    };
    let ui = |r: &str| is_ui(r) && (roles.is_empty() || roles.contains(&r));
    let mut hits = search(label, None, &ui);
    if hits.is_empty() {
        if let Some((c, n)) = label.rsplit_once('>') {
            hits = search(n, Some(c.trim()), &ui);
        }
    }
    if hits.is_empty() {
        if let Some((kind, rest)) = label.trim().split_once(' ') {
            if let Some(of_kind) = role_alias(&norm(kind)) {
                hits = search(rest, None, &|r: &str| ui(r) && of_kind.contains(&r));
            }
        }
    }
    if hits.is_empty() && roles.is_empty() {
        hits = search(label, None, &|r: &str| r == "heading");
    }
    hits
}

/// Élément qui affiche exactement ce texte, qu'il soit actionnable ou non (zone de dépôt, carte à glisser).
pub fn showing(nodes: &[RawAxNode], text: &str) -> Vec<i64> {
    let by_id = index(nodes);
    let want = norm(&clean(text));
    let mut out: Vec<i64> = nodes
        .iter()
        .filter(|n| n.role == "StaticText" && !n.ignored && norm(&clean(&n.name)) == want)
        .filter_map(|n| by_id.get(n.parent_id.as_deref()?)?.backend_dom_node_id)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Localisateur durable d'un élément : (rôle, nom, contexte). Contrairement à une ref,
/// il survit à un rechargement de page ; c'est ce que les recettes enregistrent.
pub fn locator_of(nodes: &[RawAxNode], backend: i64) -> Option<(String, String, String)> {
    let by_id = index(nodes);
    let mut cur = nodes.iter().find(|n| n.backend_dom_node_id == Some(backend))?;
    for _ in 0..8 {
        if is_ui(&cur.role) {
            break;
        }
        match cur.parent_id.as_deref().and_then(|p| by_id.get(p)) {
            Some(p) => cur = *p,
            None => break,
        }
    }
    let probe = Ctx {
        by_id: &by_id,
        refs: &mut PageRefs::default(),
        p: P::for_level(Mode::Smart, 0),
        out: Vec::new(),
        run: Vec::new(),
        prefix: String::new(),
        indent: 0,
        dry: true,
        folded: false,
    };
    let mut name = clean(&cur.name);
    if name.is_empty() {
        let mut t = String::new();
        probe.text_of(cur, &mut t, 0);
        name = clean(&t);
    }
    let ctx = context_of(&by_id, &probe, cur).unwrap_or_default();
    Some((cur.role.clone(), name, ctx))
}

/// Décrit un élément du DOM (par son backend id) sous la forme `[eN rôle nom]` :
/// on remonte jusqu'à l'élément actionnable ou au bloc nommé le plus proche.
pub fn describe(nodes: &[RawAxNode], refs: &mut PageRefs, backend: i64) -> Option<String> {
    let by_id = index(nodes);
    let mut cur = nodes.iter().find(|n| n.backend_dom_node_id == Some(backend))?;
    for _ in 0..8 {
        if is_ui(&cur.role) || matches!(cur.role.as_str(), "heading" | "cell" | "listitem" | "paragraph" | "row") {
            break;
        }
        match cur.parent_id.as_deref().and_then(|p| by_id.get(p)) {
            Some(p) => cur = *p,
            None => break,
        }
    }
    let bid = cur.backend_dom_node_id?;
    let probe = Ctx {
        by_id: &by_id,
        refs: &mut PageRefs::default(),
        p: P::for_level(Mode::Smart, 0),
        out: Vec::new(),
        run: Vec::new(),
        prefix: String::new(),
        indent: 0,
        dry: true,
        folded: false,
    };
    let mut name = clean(&cur.name);
    if name.is_empty() {
        let mut t = String::new();
        probe.text_of(cur, &mut t, 0);
        name = clean(&t);
    }
    let r = refs.ref_for(bid);
    let mut t = format!("[{r} {} {}", cur.role, truncate(&name, 70));
    let value = clean(&cur.value);
    if !value.is_empty() {
        t.push_str(&format!(" =\"{}\"", truncate(&value, 40)));
    }
    t.push(']');
    Some(t)
}

fn context_of(by_id: &HashMap<&str, &RawAxNode>, probe: &Ctx, n: &RawAxNode) -> Option<String> {
    let mut cur = n.parent_id.as_deref().and_then(|p| by_id.get(p)).copied();
    let mut depth = 0;
    while let Some(c) = cur {
        depth += 1;
        if depth > 12 {
            break;
        }
        match c.role.as_str() {
            "group" | "radiogroup" | "fieldset" if !clean(&c.name).is_empty() => {
                return Some(truncate(&clean(&c.name), 80));
            }
            "row" | "listitem" => {
                let mut t = String::new();
                probe.text_of(c, &mut t, 0);
                let t = clean(&t);
                if !t.is_empty() {
                    return Some(truncate(&t, 60));
                }
            }
            r if landmark_tag(r).is_some() => {
                let nm = clean(&c.name);
                let tag = landmark_tag(r).unwrap();
                if tag != "region" || !nm.is_empty() {
                    return Some(if nm.is_empty() { tag.to_string() } else { format!("{tag} {}", truncate(&nm, 30)) });
                }
            }
            _ => {}
        }
        cur = c.parent_id.as_deref().and_then(|p| by_id.get(p)).copied();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct B {
        nodes: Vec<RawAxNode>,
    }

    impl B {
        fn new() -> Self {
            B { nodes: Vec::new() }
        }
        fn add(&mut self, id: &str, parent: Option<&str>, role: &str, name: &str, kids: &[&str]) {
            self.nodes.push(RawAxNode {
                node_id: id.into(),
                parent_id: parent.map(String::from),
                child_ids: kids.iter().map(|s| s.to_string()).collect(),
                ignored: false,
                role: role.into(),
                name: name.into(),
                backend_dom_node_id: Some(id.trim_start_matches('n').parse::<i64>().unwrap_or(1) + 1000),
                state_flags: Vec::new(),
                value: String::new(),
                level: 0,
            });
        }
    }

    fn sample() -> B {
        let mut b = B::new();
        b.add("n1", None, "RootWebArea", "Accueil", &["n2", "n3", "n4", "n8"]);
        b.add("n2", Some("n1"), "heading", "Bienvenue", &["n20"]);
        b.add("n20", Some("n2"), "StaticText", "Bienvenue", &[]);
        b.add("n3", Some("n1"), "button", "Connexion", &["n30"]);
        b.add("n30", Some("n3"), "StaticText", "Connexion", &[]);
        b.add("n4", Some("n1"), "paragraph", "", &["n5", "n6", "n7"]);
        b.add("n5", Some("n4"), "StaticText", &"Un long texte ".repeat(20), &[]);
        b.add("n6", Some("n4"), "link", "un lien", &["n60"]);
        b.add("n60", Some("n6"), "StaticText", "un lien", &[]);
        b.add("n7", Some("n4"), "StaticText", " fin.", &[]);
        b.add("n8", Some("n1"), "contentinfo", "", &["n9"]);
        b.add("n9", Some("n8"), "link", "Mentions", &[]);
        b
    }

    #[test]
    fn rend_court_et_replie_les_liens_de_prose() {
        let b = sample();
        let mut refs = PageRefs::default();
        let out = render(&b.nodes, &mut refs, Mode::Smart, 6000, None);
        assert!(out.text.contains("# Bienvenue"), "{}", out.text);
        assert!(out.text.contains("[e1 button Connexion]"), "{}", out.text);
        // le lien en prose longue est replié : pas de ref, texte conservé
        assert!(!out.text.contains("link un lien"), "{}", out.text);
        assert!(out.text.contains("un lien"), "{}", out.text);
        assert!(out.text.contains("<footer"), "{}", out.text);
        // aucun StaticText ni doublon de nom
        assert!(!out.text.contains("StaticText"));
        assert_eq!(out.text.matches("Connexion").count(), 1);
    }

    #[test]
    fn refs_stables_entre_deux_rendus() {
        let b = sample();
        let mut refs = PageRefs::default();
        let a = render(&b.nodes, &mut refs, Mode::Smart, 6000, None);
        let c = render(&b.nodes, &mut refs, Mode::Smart, 6000, None);
        assert_eq!(a.text, c.text);
        assert_eq!(diff(&a.baseline, &c.baseline), "= aucun changement");
    }

    #[test]
    fn diff_montre_le_changement() {
        let mut b = sample();
        let mut refs = PageRefs::default();
        let a = render(&b.nodes, &mut refs, Mode::Smart, 6000, None);
        b.nodes[2].name = "Déconnexion".into();
        b.nodes[3].name = "Déconnexion".into();
        let c = render(&b.nodes, &mut refs, Mode::Smart, 6000, None);
        let d = diff(&a.baseline, &c.baseline);
        assert!(d.contains("~ [e1 button Déconnexion]"), "{d}");
        assert!(d.contains("avant: [e1 button Connexion]"), "{d}");
    }

    #[test]
    fn libelle_exact_jamais_devine() {
        let mut b = sample();
        for (id, role, name) in [("n40", "button", "Supprimer"), ("n41", "button", "Supprimer"), ("n42", "button", "Supprimer le compte"), ("n43", "textbox", "E-mail *")] {
            b.add(id, Some("n1"), role, name, &[]);
        }
        let got = |l: &str, r: &[&str]| exact(&b.nodes, l, r).into_iter().map(|h| h.backend).collect::<Vec<_>>();
        assert_eq!(got("connexion", &[]), [1003]);
        assert_eq!(got("bouton Connexion", &[]), [1003]);
        assert_eq!(got("lien Connexion", &[]), Vec::<i64>::new());
        assert_eq!(got("e-mail", crate::TEXT_ROLES), [1043]);
        assert_eq!(got("Supprimer", &[]).len(), 2, "homonymes : l'appelant doit refuser");
        assert!(got("Supprimer le", &[]).is_empty(), "un début de libellé ne suffit pas");
        assert_eq!(got("Mentions", &[]), got("footer > Mentions", &[]));
        assert!(got("nav > Mentions", &[]).is_empty());
        assert_eq!(got("Bienvenue", &[]), [1002], "titre, faute d'élément actionnable");
        // la modale recouvre la page : son bouton l'emporte
        b.add("n50", Some("n1"), "dialog", "Confirmer", &["n51"]);
        b.add("n51", Some("n50"), "button", "Supprimer", &[]);
        b.nodes[0].child_ids.push("n50".into());
        assert_eq!(exact(&b.nodes, "Supprimer", &[]).into_iter().map(|h| h.backend).collect::<Vec<_>>(), [1051]);
    }

    #[test]
    fn modale_masque_la_page() {
        let mut b = sample();
        b.add("n10", Some("n1"), "dialog", "Cookies", &["n11"]);
        b.add("n11", Some("n10"), "button", "Accepter", &[]);
        b.nodes[0].child_ids.push("n10".into());
        let mut refs = PageRefs::default();
        let out = render(&b.nodes, &mut refs, Mode::Smart, 6000, None);
        assert!(out.text.contains("modale ouverte"), "{}", out.text);
        assert!(out.text.contains("Accepter"));
        assert!(!out.text.contains("Bienvenue"));
    }

    #[test]
    fn budget_degrade_sans_deborder() {
        let mut b = B::new();
        let mut kids = Vec::new();
        for i in 0..200 {
            let id = format!("n{}", 100 + i);
            b.add(&id, Some("n1"), "paragraph", "", &[]);
            let last = b.nodes.len() - 1;
            let tid = format!("t{}", 100 + i);
            b.nodes[last].child_ids.push(tid.clone());
            b.add(&tid, Some(&id), "StaticText", &"mot ".repeat(40), &[]);
            kids.push(id);
        }
        let kids_ref: Vec<&str> = kids.iter().map(|s| s.as_str()).collect();
        b.add("n1", None, "RootWebArea", "Page", &kids_ref);
        let mut refs = PageRefs::default();
        let out = render(&b.nodes, &mut refs, Mode::Smart, 3000, None);
        assert!(out.text.len() < 3500, "{}", out.text.len());
    }

    #[test]
    fn find_trouve_un_lien_replie() {
        let b = sample();
        let mut refs = PageRefs::default();
        let hits = find(&b.nodes, &mut refs, "lien un", 5, None, &[]);
        assert!(hits.iter().any(|h| h.text.contains("link un lien")), "{:?}", hits.iter().map(|h| &h.text).collect::<Vec<_>>());
        let hits = find(&b.nodes, &mut refs, "bouton connexion", 5, None, &[]);
        assert!(hits[0].text.contains("button Connexion"));
    }
}
