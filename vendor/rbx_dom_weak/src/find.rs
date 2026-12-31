//! Finding the few instances of a DOM that something wants.
//!
//! Walking a tree follows a pointer per instance, 50 to 100 ms for a place of
//! 700 000, and every part of a session starting up looks for instances of
//! its own. Reading them in the order they are stored takes a tenth of that;
//! what is found is put in tree order after.

use std::collections::VecDeque;

use ahash::AHashMap;
use rbx_types::Ref;

use crate::{dom::WeakDom, Instance};

/// The order `WeakDom::find` lists instances in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeOrder {
    /// As `WeakDom::descendants_of`: level by level.
    ByLevel,
    /// As `Instance:GetDescendants`: each before its children, those in order.
    DepthFirst,
    /// Each before its children, the last child first.
    DepthFirstBackwards,
}

/// Fewer instances than this are walked.
const WORTH_SCANNING: usize = 1024;
/// One found among fewer than this many: the tree is walked after all.
const FEW_IN: usize = 16;

impl WeakDom {
    /// The instances `wants` picks among `root` and all below it, but for the
    /// trees of `skipped`, in `order`. `wants` is also asked about instances
    /// that are elsewhere, and may be asked twice.
    pub fn find(&self, root: Ref, order: TreeOrder, skipped: &[Ref], mut wants: impl FnMut(&Instance) -> bool) -> Vec<Ref> {
        if self.len() >= WORTH_SCANNING {
            let limit = self.len() / FEW_IN;
            let mut found = Vec::new();
            for i in self.instances() {
                if wants(i) {
                    found.push(i.referent());
                    if found.len() > limit {
                        break;
                    }
                }
            }
            if found.len() <= limit {
                return self.in_tree_order(root, order, skipped, found);
            }
        }
        let mut found = Vec::new();
        let mut queue = VecDeque::from([root]);
        while let Some(r) = if order == TreeOrder::ByLevel { queue.pop_front() } else { queue.pop_back() } {
            let Some(i) = self.get_by_ref(r).filter(|_| !skipped.contains(&r)) else { continue };
            if wants(i) {
                found.push(r);
            }
            match order {
                TreeOrder::DepthFirst => queue.extend(i.children().iter().rev()),
                TreeOrder::ByLevel | TreeOrder::DepthFirstBackwards => queue.extend(i.children()),
            }
        }
        found
    }

    /// `find` for the instances whose class `wants` picks.
    pub fn find_classes(&self, root: Ref, order: TreeOrder, skipped: &[Ref], wants: impl Fn(&str) -> bool) -> Vec<Ref> {
        let mut known: ustr::UstrMap<bool> = Default::default();
        self.find(root, order, skipped, |i| *known.entry(i.class).or_insert_with(|| wants(i.class.as_str())))
    }

    fn in_tree_order(&self, root: Ref, order: TreeOrder, skipped: &[Ref], found: Vec<Ref>) -> Vec<Ref> {
        // Where each child of a parent whose children have moved is.
        let mut moved: AHashMap<Ref, AHashMap<Ref, u32>> = AHashMap::default();
        let mut path_of = |r: Ref| {
            let mut path = Vec::new();
            let mut at = r;
            loop {
                if skipped.contains(&at) {
                    return None;
                }
                if at == root {
                    path.reverse();
                    return Some((path, r));
                }
                let i = self.get_by_ref(at)?;
                let parent = self.get_by_ref(i.parent())?;
                let siblings = parent.children();
                let index = if siblings.get(i.child_index as usize) == Some(&at) {
                    i.child_index
                } else {
                    let places = moved
                        .entry(i.parent())
                        .or_insert_with(|| siblings.iter().zip(0..).map(|(c, index)| (*c, index)).collect());
                    *places.get(&at)?
                };
                path.push(if order == TreeOrder::DepthFirstBackwards { u32::MAX - index } else { index });
                at = i.parent();
            }
        };
        let mut placed: Vec<(Vec<u32>, Ref)> = found.into_iter().filter_map(&mut path_of).collect();
        // (a path sorts before those it starts)
        match order {
            TreeOrder::ByLevel => placed.sort_unstable_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| a.cmp(b))),
            TreeOrder::DepthFirst | TreeOrder::DepthFirstBackwards => placed.sort_unstable_by(|(a, _), (b, _)| a.cmp(b)),
        }
        placed.into_iter().map(|(_, r)| r).collect()
    }
}
