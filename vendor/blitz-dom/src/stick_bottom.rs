//! Sivryn patch: follow live content until the reader scrolls up. A keyed
//! pane can be unmounted while reading (e.g. hiding a call's side chat).
//! Keep a short, document-local history of positions, never message text.

use crate::{BaseDocument, Node};
use std::collections::VecDeque;

const ATTR: &str = "data-stick-bottom";
const ANCHOR: &str = "data-scroll-anchor";
const MAX_POSITIONS: usize = 64;

struct Position {
    key: String,
    offset: f64,
    anchor: Option<Anchor>,
}
struct Anchor {
    node: usize,
    key: String,
    inset: f64,
}

#[derive(Default)]
pub(crate) struct Positions(VecDeque<Position>);

fn attr<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.attrs()?.iter().find(|a| &*a.name.local == name).map(|a| a.value.as_str())
}

/// Record only explicit wheel/scrollbar movement. A collapsed layout with a
/// zero scroll range must not silently put the reader back in follow mode.
pub(crate) fn after_scroll(doc: &mut BaseDocument, node: usize) {
    let Some(pane) = doc.get_node(node) else { return };
    let Some(key) = attr(pane, ATTR) else { return };
    let offset = pane.scroll_offset.y;
    let bottom = pane.final_layout.scroll_height() as f64;
    if bottom <= 0.0 {
        return;
    }
    let key = key.to_owned();
    let anchor = pane.children.iter().find_map(|&id| {
        let msg = doc.get_node(id)?;
        let layout = &msg.final_layout;
        let inset = offset - layout.location.y as f64;
        if layout.size.height <= 0.0 || inset >= layout.size.height as f64 {
            return None;
        }
        Some(Anchor { node: id, key: attr(msg, ANCHOR)?.to_owned(), inset })
    });
    let positions = &mut doc.scroll_positions.0;
    positions.retain(|p| p.key != key);
    if offset < bottom - 2.0 {
        positions.push_front(Position { key, offset, anchor });
        positions.truncate(MAX_POSITIONS);
    }
}

impl Position {
    fn restored(&self, doc: &BaseDocument, pane: usize) -> f64 {
        let Some(a) = &self.anchor else { return self.offset };
        let matches = |id: usize| {
            let msg = doc.get_node(id)?;
            if msg.parent != Some(pane) || attr(msg, ANCHOR)? != a.key {
                return None;
            }
            let layout = &msg.final_layout;
            let height = layout.size.height as f64;
            // After reflow the message may be shorter than the original inset.
            (height > 0.0).then(|| layout.location.y as f64 + a.inset.min((height - 1.0).max(0.0)))
        };
        // Node IDs are a fast path only; the stable message key wins after a remount.
        matches(a.node).or_else(|| doc.nodes[pane].children.iter().copied().find_map(matches)).unwrap_or(self.offset)
    }
}

pub(crate) fn apply(doc: &mut BaseDocument) {
    let updates: Vec<_> = doc
        .nodes
        .iter()
        .filter_map(|(id, node)| {
            let key = attr(node, ATTR)?;
            if node.final_layout.size.height <= 0.0 {
                return None;
            }
            let bottom = (node.final_layout.scroll_height() as f64).max(0.0);
            let y = doc
                .scroll_positions
                .0
                .iter()
                .find(|p| p.key == key)
                .map_or(bottom, |p| p.restored(doc, id).clamp(0.0, bottom));
            (node.scroll_offset.y != y).then_some((id, y))
        })
        .collect();
    for (id, y) in updates {
        doc.nodes[id].scroll_offset.y = y;
    }
}
