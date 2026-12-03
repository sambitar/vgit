use vgit_core::{Conflict, NodeId, PropValue, SceneChange, SceneDiff, SceneNode};

#[derive(Default)]
pub(crate) struct Counts {
    pub total: usize,
    pub added: usize,
    pub removed: usize,
    pub moved: usize,
    pub reordered: usize,
    pub prop: usize,
    pub other: usize,
    pub conflict: usize,
}

pub(crate) fn counts(diff: &SceneDiff, conflicts: &[Conflict]) -> Counts {
    let mut counts = Counts {
        conflict: conflicts.len(),
        ..Counts::default()
    };
    for change in &diff.changes {
        counts.total += 1;
        match change {
            SceneChange::NodeAdded { .. } => counts.added += 1,
            SceneChange::NodeRemoved { .. } => counts.removed += 1,
            SceneChange::NodeMoved { .. } => counts.moved += 1,
            SceneChange::NodeReordered { .. } => counts.reordered += 1,
            SceneChange::PropChanged { .. } => counts.prop += 1,
            SceneChange::NodeKindChanged { .. } | SceneChange::AssetChanged { .. } => {
                counts.other += 1
            }
        }
    }
    counts.total += counts.conflict;
    counts
}

pub(crate) fn render_change_list(diff: &SceneDiff, conflicts: &[Conflict]) -> String {
    if diff.changes.is_empty() && conflicts.is_empty() {
        return "<p class=\"empty-state\">No semantic changes or conflicts.</p>".to_owned();
    }

    let mut out = String::new();
    for change in &diff.changes {
        out.push_str(&render_change(change));
    }
    for (index, conflict) in conflicts.iter().enumerate() {
        out.push_str(&render_conflict(index, conflict));
    }
    out
}

fn render_change(change: &SceneChange) -> String {
    let category = category(change);
    let node_id = node_id(change);
    let node_attr = node_id
        .map(|id| format!(" data-node-id=\"{}\"", escape_html(id.as_str())))
        .unwrap_or_default();
    let (badge, body) = match change {
        SceneChange::NodeAdded { node } => (
            "added",
            format!(
                "<code class=\"node-id\">{}</code><span class=\"node-kind\">{}</span>",
                escape_html(node.id.as_str()),
                escape_html(&node.kind)
            ),
        ),
        SceneChange::NodeRemoved { node } => (
            "removed",
            format!(
                "<code class=\"node-id\">{}</code><span class=\"node-kind\">{}</span>",
                escape_html(node.id.as_str()),
                escape_html(&node.kind)
            ),
        ),
        SceneChange::NodeMoved {
            node_id,
            from_parent,
            to_parent,
            from_index,
            to_index,
        } => (
            "moved",
            format!(
                "<code class=\"node-id\">{}</code><span class=\"path\">{} <span class=\"arrow\">→</span> {}</span><span class=\"indexes\">index {from_index} → {to_index}</span>",
                escape_html(node_id.as_str()),
                parent_label(from_parent.as_ref()),
                parent_label(to_parent.as_ref())
            ),
        ),
        SceneChange::NodeReordered {
            parent,
            before,
            after,
        } => (
            "reordered",
            format!(
                "<code class=\"node-id\">{}</code><span class=\"path\">children reordered</span><span class=\"indexes\">{} → {} siblings</span>",
                escape_html(parent.as_str()),
                before.len(),
                after.len()
            ),
        ),
        SceneChange::NodeKindChanged {
            node_id,
            before,
            after,
        } => (
            "other",
            format!(
                "<code class=\"node-id\">{}</code><span class=\"path\">kind <code>{}</code> <span class=\"arrow\">→</span> <code>{}</code></span>",
                escape_html(node_id.as_str()),
                escape_html(before),
                escape_html(after)
            ),
        ),
        SceneChange::PropChanged {
            node_id,
            field,
            before,
            after,
        } => (
            "prop",
            format!(
                "<code class=\"node-id\">{}</code><span class=\"field\">{}</span><span class=\"values\">{} <span class=\"arrow\">→</span> {}</span>",
                escape_html(node_id.as_str()),
                escape_html(field),
                option_value_html(before.as_ref()),
                option_value_html(after.as_ref())
            ),
        ),
        SceneChange::AssetChanged {
            node_id,
            before,
            after,
        } => (
            "other",
            format!(
                "<code class=\"node-id\">{}</code><span class=\"path\">assets</span><span class=\"values\">{} <span class=\"arrow\">→</span> {}</span>",
                escape_html(node_id.as_str()),
                hashes_html(before),
                hashes_html(after)
            ),
        ),
    };

    format!(
        "<button type=\"button\" class=\"change-item\" data-category=\"{category}\"{node_attr}><span class=\"badge badge-{category}\">{badge}</span><span class=\"change-body\">{body}</span></button>"
    )
}

fn render_conflict(index: usize, conflict: &Conflict) -> String {
    let node_attr = format!(
        " data-node-id=\"{}\"",
        escape_html(conflict.node_id.as_str())
    );
    format!(
        "<button type=\"button\" class=\"change-item conflict-item\" data-category=\"conflict\"{node_attr}><span class=\"badge badge-conflict\">conflict {index}</span><span class=\"change-body\"><code class=\"node-id\">{}</code><span class=\"field\">{}</span><span class=\"conflict-grid\"><span><span class=\"micro-label\">base</span>{}</span><span><span class=\"micro-label\">ours</span>{}</span><span><span class=\"micro-label\">theirs</span>{}</span></span><span class=\"provisional\">merged graph keeps “ours” until resolved</span></span></button>",
        escape_html(conflict.node_id.as_str()),
        escape_html(&conflict.field),
        option_value_html(conflict.base.as_ref()),
        option_value_html(conflict.ours.as_ref()),
        option_value_html(conflict.theirs.as_ref())
    )
}

pub(crate) fn render_token_table(diff: &SceneDiff, conflicts: &[Conflict]) -> String {
    if diff.changes.is_empty() && conflicts.is_empty() {
        return "<p class=\"empty-state\">No token changes or conflicts.</p>".to_owned();
    }

    let mut rows = String::new();
    for change in &diff.changes {
        let path = node_id(change)
            .map(|id| format!("<code>{}</code>", escape_html(id.as_str())))
            .unwrap_or_else(|| "<span class=\"muted\">—</span>".to_owned());
        let (operation, before, after) = match change {
            SceneChange::NodeAdded { node } => {
                ("added".to_owned(), absent(), node_summary_html(node))
            }
            SceneChange::NodeRemoved { node } => {
                ("removed".to_owned(), node_summary_html(node), absent())
            }
            SceneChange::NodeMoved {
                from_parent,
                to_parent,
                ..
            } => (
                "moved".to_owned(),
                parent_label(from_parent.as_ref()),
                parent_label(to_parent.as_ref()),
            ),
            SceneChange::NodeReordered { before, after, .. } => (
                "reordered".to_owned(),
                plain_value(&format!("{} siblings", before.len())),
                plain_value(&format!("{} siblings", after.len())),
            ),
            SceneChange::NodeKindChanged { before, after, .. } => {
                ("kind".to_owned(), plain_value(before), plain_value(after))
            }
            SceneChange::PropChanged {
                field,
                before,
                after,
                ..
            } => (
                format!("property <code>{}</code>", escape_html(field)),
                option_value_html(before.as_ref()),
                option_value_html(after.as_ref()),
            ),
            SceneChange::AssetChanged { before, after, .. } => {
                ("assets".to_owned(), hashes_html(before), hashes_html(after))
            }
        };
        rows.push_str(&format!(
            "<tr><td>{path}</td><td>{operation}</td><td>{before}</td><td>{after}</td></tr>"
        ));
    }

    for conflict in conflicts {
        rows.push_str(&format!(
            "<tr class=\"conflict-row\"><td><code>{}</code></td><td>conflict <code>{}</code></td><td>{}</td><td><div><span class=\"micro-label\">ours</span>{}</div><div><span class=\"micro-label\">theirs</span>{}</div></td></tr>",
            escape_html(conflict.node_id.as_str()),
            escape_html(&conflict.field),
            option_value_html(conflict.base.as_ref()),
            option_value_html(conflict.ours.as_ref()),
            option_value_html(conflict.theirs.as_ref())
        ));
    }

    format!(
        "<div class=\"table-wrap\"><table class=\"token-table\"><thead><tr><th>Token path</th><th>Change</th><th>Before</th><th>After</th></tr></thead><tbody>{rows}</tbody></table></div>"
    )
}

fn category(change: &SceneChange) -> &'static str {
    match change {
        SceneChange::NodeAdded { .. } => "added",
        SceneChange::NodeRemoved { .. } => "removed",
        SceneChange::NodeMoved { .. } => "moved",
        SceneChange::NodeReordered { .. } => "reordered",
        SceneChange::PropChanged { .. } => "prop",
        SceneChange::NodeKindChanged { .. } | SceneChange::AssetChanged { .. } => "other",
    }
}

fn node_id(change: &SceneChange) -> Option<&NodeId> {
    match change {
        SceneChange::NodeAdded { node } | SceneChange::NodeRemoved { node } => Some(&node.id),
        SceneChange::NodeMoved { node_id, .. }
        | SceneChange::NodeKindChanged { node_id, .. }
        | SceneChange::PropChanged { node_id, .. }
        | SceneChange::AssetChanged { node_id, .. } => Some(node_id),
        SceneChange::NodeReordered { parent, .. } => Some(parent),
    }
}

fn node_summary_html(node: &SceneNode) -> String {
    if let Some(value) = node.props.get("$value") {
        return value_html(value);
    }
    if node.props.is_empty() {
        return plain_value(&node.kind);
    }
    let summary = node
        .props
        .iter()
        .map(|(key, value)| format!("{key}={}", compact_value(value)))
        .collect::<Vec<_>>()
        .join(", ");
    plain_value(&summary)
}

fn parent_label(parent: Option<&NodeId>) -> String {
    match parent {
        Some(parent) => format!("<code>{}</code>", escape_html(parent.as_str())),
        None => "<span class=\"muted\">root</span>".to_owned(),
    }
}

fn absent() -> String {
    "<span class=\"absent\">absent</span>".to_owned()
}

fn plain_value(value: &str) -> String {
    format!("<code>{}</code>", escape_html(value))
}

fn option_value_html(value: Option<&PropValue>) -> String {
    value.map(value_html).unwrap_or_else(absent)
}

fn value_html(value: &PropValue) -> String {
    if let Some(css) = color_css(value) {
        return format!(
            "<span class=\"color-value\"><span class=\"swatch\" style=\"background-color:{}\"></span><code>{}</code></span>",
            escape_html(css),
            escape_html(&display_value(value))
        );
    }
    format!(
        "<code class=\"value\">{}</code>",
        escape_html(&display_value(value))
    )
}

fn hashes_html(hashes: &[vgit_core::BlobHash]) -> String {
    if hashes.is_empty() {
        return "<span class=\"absent\">none</span>".to_owned();
    }
    let labels = hashes
        .iter()
        .map(|hash| {
            let hex = hash.to_hex();
            format!("{}…", &hex[..10])
        })
        .collect::<Vec<_>>()
        .join(", ");
    plain_value(&labels)
}

fn display_value(value: &PropValue) -> String {
    let raw = compact_value(value);
    truncate(&raw, 160)
}

fn compact_value(value: &PropValue) -> String {
    match value {
        PropValue::Null => "null".to_owned(),
        PropValue::Bool(value) => value.to_string(),
        PropValue::Number(value) => {
            if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
                format!("{}", *value as i64)
            } else {
                format!("{value}")
            }
        }
        PropValue::String(value) => format!("\"{value}\""),
        PropValue::Color(value) => value.clone(),
        PropValue::List(values) => format!(
            "[{}]",
            values
                .iter()
                .map(compact_value)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        PropValue::Map(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!("{key}: {}", compact_value(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn color_css(value: &PropValue) -> Option<&str> {
    match value {
        PropValue::Color(value) => safe_css_color(value),
        PropValue::String(value) if is_hex_color(value) => safe_css_color(value),
        _ => None,
    }
}

fn is_hex_color(value: &str) -> bool {
    let value = value.trim();
    value.starts_with('#')
        && matches!(value.len(), 4 | 5 | 7 | 9)
        && value[1..]
            .chars()
            .all(|character| character.is_ascii_hexdigit())
}

fn safe_css_color(value: &str) -> Option<&str> {
    let value = value.trim();
    if value.is_empty() || value.len() > 64 {
        return None;
    }
    if is_hex_color(value) {
        return Some(value);
    }
    let lower = value.to_ascii_lowercase();
    if (lower.starts_with("rgb(")
        || lower.starts_with("rgba(")
        || lower.starts_with("hsl(")
        || lower.starts_with("hsla("))
        && lower.ends_with(')')
        && lower.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '(' | ')' | ',' | '.' | '%' | ' ' | '/' | '-' | '+'
                )
        })
    {
        return Some(value);
    }
    if lower
        .chars()
        .all(|character| character.is_ascii_alphabetic())
    {
        return Some(value);
    }
    None
}

pub(crate) fn escape_html(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            _ => output.push(character),
        }
    }
    output
}
