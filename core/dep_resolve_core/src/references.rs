//! Reference collection: the names a definition mentions.
//!
//! A reference is any `identifier` inside a definition node — decorators,
//! parameter annotations and defaults, return type, body. Two positions are
//! excluded by syntax because they never name a module-level symbol:
//!
//!   the attribute side of `obj.attr`   (`attr` is looked up on `obj`)
//!   the name of a keyword argument     (`name` in `f(name=value)`)
//!
//! Nothing is excluded by scope: parameters, locals and the definition's own
//! name are all returned. The caller matches the names against what the file
//! defines and imports, so a local that shadows a module-level name pulls
//! that symbol in. The collector over-includes; it never omits.
//!
//! What a name is looked up on can itself be a module, so `Mentions` keeps the
//! `a.b.c` chains of names beside the bare names, for a caller that follows
//! `module.name`. `attribute_paths` answers the narrower question of what is
//! taken from one name, and whether it is also used by itself.

use std::collections::BTreeSet;

use tree_sitter::Node;

use crate::ts::{find_nodes_by_type, node_text};

/// The names a piece of code mentions: bare names, and `a.b.c` chains of names.
#[derive(Default)]
pub struct Mentions {
    pub names: BTreeSet<String>,
    pub chains: BTreeSet<String>,
}

/// Add what a piece of code mentions: its names, and its chains of names.
pub fn add_mentions(mentions: &mut Mentions, node: Node, source: &[u8]) {
    mentions.names.extend(collect_references(node, source));
    for attribute in find_nodes_by_type(node, "attribute") {
        let chain = node_text(attribute, source);
        if is_name_chain(chain) {
            mentions.chains.insert(chain.to_string());
        }
    }
}

/// Whether text is `a.b.c`: names joined by dots, nothing else.
fn is_name_chain(text: &str) -> bool {
    text.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// Collect every name mentioned inside `definition`, sorted and deduplicated.
///
/// Pass the outer `decorated_definition` node when there is one, so that the
/// decorators are part of what is searched.
pub fn collect_references(definition: Node, source: &[u8]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    collect_into(definition, source, &mut names);
    names
}

fn collect_into(node: Node, source: &[u8], names: &mut BTreeSet<String>) {
    if node.kind() == "identifier" {
        if !is_excluded_position(node) {
            names.insert(node_text(node, source).to_string());
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_into(child, source, names);
    }
}

/// What `code` takes from `name`, one path of attributes per kind of use:
/// `["a", "b"]` for `name.a.b`, and the empty path where `name` is used by
/// itself, as when it is passed on. The import that binds it is not a use.
pub fn attribute_paths(code: Node, source: &[u8], name: &str) -> BTreeSet<Vec<String>> {
    find_nodes_by_type(code, "identifier")
        .into_iter()
        .filter(|identifier| node_text(*identifier, source) == name)
        .filter(|identifier| !is_excluded_position(*identifier) && !is_in_import(*identifier))
        .map(|identifier| attribute_path_from(identifier, source))
        .collect()
}

/// The attributes looked up on an identifier, one after another.
fn attribute_path_from(identifier: Node, source: &[u8]) -> Vec<String> {
    let mut path = Vec::new();
    let mut object = identifier;
    while let Some(attribute) = object.parent().filter(|parent| is_attribute_of(*parent, object)) {
        path.extend(attribute.child_by_field_name("attribute").map(|name| node_text(name, source).to_string()));
        object = attribute;
    }
    path
}

/// True when `node` is `object.something`.
fn is_attribute_of(node: Node, object: Node) -> bool {
    node.kind() == "attribute" && node.child_by_field_name("object").is_some_and(|field_node| field_node.id() == object.id())
}

fn is_in_import(identifier: Node) -> bool {
    std::iter::successors(identifier.parent(), |node| node.parent())
        .any(|node| matches!(node.kind(), "import_from_statement" | "import_statement"))
}

/// True when the identifier sits where it cannot name a module-level symbol.
fn is_excluded_position(identifier: Node) -> bool {
    let Some(parent) = identifier.parent() else {
        return false;
    };
    let excluded_field = match parent.kind() {
        "attribute" => "attribute",
        "keyword_argument" => "name",
        _ => return false,
    };
    parent
        .child_by_field_name(excluded_field)
        .is_some_and(|field_node| field_node.id() == identifier.id())
}
