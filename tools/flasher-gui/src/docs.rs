use std::fs;
use std::path::{Path, PathBuf};

use iced::widget::markdown;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DocKind {
    Guide,
    BloatStorage,
    Notices,
}

impl DocKind {
    pub fn rel_path(self) -> &'static str {
        match self {
            Self::Guide => "README.md",
            Self::BloatStorage => "docs/bloat-storage.md",
            Self::Notices => "THIRD-PARTY-NOTICES.md",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Guide => "User Guide",
            Self::BloatStorage => "Bloat Storage",
            Self::Notices => "Third-Party Notices",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DocTopic {
    pub label: String,
    pub rel_offset: f32,
}

impl PartialEq for DocTopic {
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label
    }
}

impl std::fmt::Display for DocTopic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Clone, Debug)]
pub struct SearchMatch {
    pub rel_offset: f32,
    pub preview: String,
}

pub struct DocState {
    pub active_doc: DocKind,
    pub current_path: PathBuf,
    pub raw_markdown: String,
    pub content: markdown::Content,
    pub topics: Vec<DocTopic>,
    pub selected_topic: Option<DocTopic>,
    pub search_query: String,
    pub matches: Vec<SearchMatch>,
    pub active_match: Option<usize>,
}

impl DocState {
    pub fn load_root(root: &Path) -> Self {
        let path = root.join(DocKind::Guide.rel_path());
        let raw = fs::read_to_string(&path)
            .unwrap_or_else(|_| String::from("# Flasher Builder\n\nDocumentation files were not found beside the application."));
        let (content, topics) = parse_doc_content(&raw);
        let selected_topic = topics.first().cloned();
        Self {
            active_doc: DocKind::Guide,
            current_path: path,
            raw_markdown: raw,
            content,
            topics,
            selected_topic,
            search_query: String::new(),
            matches: Vec::new(),
            active_match: None,
        }
    }

    pub fn open_kind(&mut self, root: &Path, kind: DocKind) {
        self.active_doc = kind;
        let path = root.join(kind.rel_path());
        self.open_path(&path);
    }

    pub fn open_path(&mut self, path: &Path) -> bool {
        let Ok(raw) = fs::read_to_string(path) else {
            return false;
        };
        if path.ends_with("README.md") {
            self.active_doc = DocKind::Guide;
        } else if path.ends_with("bloat-storage.md") {
            self.active_doc = DocKind::BloatStorage;
        } else if path.ends_with("THIRD-PARTY-NOTICES.md") {
            self.active_doc = DocKind::Notices;
        }
        let (content, topics) = parse_doc_content(&raw);
        self.current_path = path.to_path_buf();
        self.raw_markdown = raw;
        self.content = content;
        self.topics = topics;
        self.selected_topic = self.topics.first().cloned();
        self.recompute_matches();
        true
    }

    pub fn find_anchor_offset(&self, anchor: &str) -> Option<f32> {
        let clean = anchor.trim_start_matches('#').to_ascii_lowercase();
        self.topics
            .iter()
            .find(|t| slugify(t.label.trim_start_matches("  · ")) == clean)
            .map(|t| t.rel_offset)
    }

    pub fn update_search(&mut self, query: &str) -> Option<f32> {
        self.search_query = query.to_string();
        self.recompute_matches();
        self.current_match_offset()
    }

    pub fn next_match(&mut self) -> Option<f32> {
        if self.matches.is_empty() {
            return None;
        }
        let next = match self.active_match {
            Some(i) => (i + 1) % self.matches.len(),
            None => 0,
        };
        self.active_match = Some(next);
        self.current_match_offset()
    }

    pub fn current_match_offset(&self) -> Option<f32> {
        let i = self.active_match?;
        self.matches.get(i).map(|m| m.rel_offset)
    }

    pub fn match_summary(&self) -> String {
        if self.search_query.trim().is_empty() {
            return String::new();
        }
        if self.matches.is_empty() {
            return String::from("No matches");
        }
        let cur = self.active_match.unwrap_or(0) + 1;
        format!("{cur} / {}", self.matches.len())
    }

    fn recompute_matches(&mut self) {
        self.matches.clear();
        self.active_match = None;
        let q = self.search_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return;
        }
        let lines: Vec<&str> = self.raw_markdown.lines().collect();
        let total = lines.len().max(1) as f32;
        for (idx, line) in lines.iter().enumerate() {
            if line.to_ascii_lowercase().contains(&q) {
                let snippet = line.trim().chars().take(68).collect::<String>();
                self.matches.push(SearchMatch {
                    rel_offset: (idx as f32 / total).clamp(0.0, 1.0),
                    preview: format!("L{}: {snippet}", idx + 1),
                });
            }
        }
        if !self.matches.is_empty() {
            self.active_match = Some(0);
        }
    }
}

fn parse_doc_content(raw: &str) -> (markdown::Content, Vec<DocTopic>) {
    let content = markdown::Content::parse(raw);
    let mut topics = Vec::new();
    let lines: Vec<&str> = raw.lines().collect();
    let total = lines.len().max(1) as f32;
    let mut in_fence = false;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            topics.push(DocTopic {
                label: rest.trim().to_string(),
                rel_offset: (idx as f32 / total).clamp(0.0, 1.0),
            });
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            topics.push(DocTopic {
                label: rest.trim().to_string(),
                rel_offset: (idx as f32 / total).clamp(0.0, 1.0),
            });
        } else if let Some(rest) = trimmed.strip_prefix("### ") {
            topics.push(DocTopic {
                label: format!("  · {}", rest.trim()),
                rel_offset: (idx as f32 / total).clamp(0.0, 1.0),
            });
        }
    }

    if topics.is_empty() {
        topics.push(DocTopic {
            label: String::from("Overview"),
            rel_offset: 0.0,
        });
    }
    (content, topics)
}

pub fn slugify(heading: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in heading.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-') && !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}
