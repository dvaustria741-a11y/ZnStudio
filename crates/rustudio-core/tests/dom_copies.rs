//! A DOM's copies share their instances until one writes: whatever is done
//! to one, in any order, only it changes. Checked against plain maps that
//! are copied whole, and `WeakDom::find` against walking the tree.

use std::collections::BTreeMap;

use rbx_dom_weak::types::{Ref, UniqueId, Variant};
use rbx_dom_weak::{ref_order, ustr, InstanceBuilder, TreeOrder, WeakDom};

/// Small, fast and the same on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % sides
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Plain {
    name: String,
    parent: Ref,
    /// (in no order: a DOM swaps the last child in for a removed one)
    children: Vec<u128>,
    size: Option<Variant>,
}

type Model = BTreeMap<u128, Plain>;

fn listed(dom: &WeakDom) -> Model {
    let plain = |r: Ref| {
        let i = dom.get_by_ref(r).unwrap();
        let mut children: Vec<u128> = i.children().iter().map(|c| ref_order(*c)).collect();
        children.sort_unstable();
        let size = i.properties.get(&ustr("Size")).cloned();
        Plain { name: i.name.clone(), parent: i.parent(), children, size }
    };
    dom.instances().map(|i| (ref_order(i.referent()), plain(i.referent()))).collect()
}

fn subtree(model: &Model, top: u128) -> Vec<u128> {
    let mut all = vec![top];
    let mut at = 0;
    while at < all.len() {
        all.extend(model[&all[at]].children.clone());
        at += 1;
    }
    all
}

fn unlist(model: &mut Model, r: u128) {
    let parent = ref_order(model[&r].parent);
    if let Some(p) = model.get_mut(&parent) {
        p.children.retain(|c| *c != r);
    }
}

fn list(model: &mut Model, r: u128, parent: Ref) {
    model.get_mut(&r).unwrap().parent = parent;
    if let Some(p) = model.get_mut(&ref_order(parent)) {
        p.children.push(r);
        p.children.sort_unstable();
    }
}

fn change(dom: &mut WeakDom, model: &mut Model, dice: &mut Dice, round: usize) {
    let root = dom.root_ref();
    let all: Vec<Ref> = dom.descendants().map(|i| i.referent()).collect();
    let one = all[dice.roll(all.len())];
    let id = ref_order(one);
    match dice.roll(6) {
        0 | 1 => {
            let size = Variant::Float32(round as f32);
            let built = InstanceBuilder::new("Part").with_name(format!("New{round}")).with_property("Size", size.clone());
            let new = dom.insert(one, built);
            let plain = Plain { name: format!("New{round}"), parent: Ref::none(), children: vec![], size: Some(size) };
            model.insert(ref_order(new), plain);
            list(model, ref_order(new), one);
        }
        2 => {
            let i = dom.get_by_ref_mut(one).unwrap();
            i.name = format!("Renamed{round}");
            i.properties.insert(ustr("Size"), Variant::Float32(-1.0));
            let plain = model.get_mut(&id).unwrap();
            (plain.name, plain.size) = (format!("Renamed{round}"), Some(Variant::Float32(-1.0)));
        }
        3 if one != root && subtree(model, id).len() < 200 => {
            dom.destroy(one);
            let gone = subtree(model, id);
            unlist(model, id);
            gone.iter().for_each(|r| {
                model.remove(r);
            });
        }
        4 if one != root => {
            let to = all[dice.roll(all.len())];
            if !subtree(model, id).contains(&ref_order(to)) {
                dom.transfer_within(one, to);
                unlist(model, id);
                list(model, id, to);
            }
        }
        _ => {
            dom.share_properties();
        }
    }
}

/// `count` instances in models of forty.
fn place(count: usize) -> WeakDom {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut model = dom.root_ref();
    for n in 1..count {
        let size = Variant::Float32((n % 7) as f32);
        let built = InstanceBuilder::new(["Part", "Folder", "Sound"][n % 3]).with_property("Size", size);
        let new = dom.insert(model, built.with_name(format!("I{n}")));
        if n % 40 == 0 {
            model = new;
        }
    }
    dom
}

#[test]
fn a_copy_changes_alone() {
    // (so many that a write doesn't copy them all, and few that it does)
    for (seed, count, rounds) in [(1, 5000, 900), (2, 5000, 900), (3, 5000, 900), (4, 400, 1500), (5, 400, 1500)] {
        let mut dice = Dice(seed);
        let first = place(count);
        let model = listed(&first);
        let mut copies = vec![(first, model)];
        let mut tables: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        for round in 0..rounds {
            let at = dice.roll(copies.len());
            // Tables of their own are asked for, come later, or never do.
            match dice.roll(30) {
                0 | 1 => tables.extend(copies[at].0.own_table().map(|make| Box::new(make) as Box<dyn FnOnce() + Send>)),
                2 | 3 if !tables.is_empty() => tables.swap_remove(dice.roll(tables.len()))(),
                4 if !tables.is_empty() => drop(tables.swap_remove(dice.roll(tables.len()))),
                _ => {}
            }
            if dice.roll(40) == 0 {
                if copies.len() < 5 {
                    let copy = copies[at].clone();
                    copies.push(copy);
                } else {
                    copies.swap_remove(at);
                }
                continue;
            }
            let (dom, model) = &mut copies[at];
            change(dom, model, &mut dice, round);
            if round % 90 == 0 {
                for (dom, model) in &copies {
                    assert_eq!(&listed(dom), model, "seed {seed}, round {round}");
                    assert_eq!(dom.len(), model.len());
                }
            }
        }
        for (dom, model) in &copies {
            assert_eq!(&listed(dom), model, "seed {seed}");
        }
    }
}

/// More changed than goes back into the shared table with one write.
#[test]
fn a_copy_that_changed_a_lot_changes_alone() {
    let kept = place(12_000);
    let before = listed(&kept);
    let mut copy = kept.clone();
    let refs: Vec<Ref> = copy.descendants().map(|i| i.referent()).skip(1).collect();
    for r in &refs[..6000] {
        copy.get_by_ref_mut(*r).unwrap().name = "Changed".into();
    }
    let changed = listed(&copy);
    assert_eq!(listed(&kept), before);
    drop(kept);
    // Alone again: in the table, and over it.
    copy.get_by_ref_mut(refs[8000]).unwrap().name = "Later".into();
    copy.get_by_ref_mut(refs[10]).unwrap().name = "Again".into();
    let mut expected = changed;
    expected.get_mut(&ref_order(refs[8000])).unwrap().name = "Later".into();
    expected.get_mut(&ref_order(refs[10])).unwrap().name = "Again".into();
    assert_eq!(listed(&copy), expected);
    let (root, raw) = copy.into_raw();
    assert_eq!((root == Ref::none(), raw.len()), (false, expected.len()));
    assert!(raw.iter().all(|(r, i)| i.name == expected[&ref_order(*r)].name));
}

/// A table made on another thread takes over with all that changed since.
#[test]
fn a_copy_gets_a_table_of_its_own() {
    let kept = place(12_000);
    let before = listed(&kept);
    let mut copy = kept.clone();
    let refs: Vec<Ref> = copy.descendants().map(|i| i.referent()).skip(1).collect();
    let rename = |copy: &mut WeakDom, r: Ref| copy.get_by_ref_mut(r).unwrap().name = "Changed".into();
    rename(&mut copy, refs[1]);
    let make = copy.own_table().expect("it shares its table");
    assert!(copy.own_table().is_none(), "one is on its way");
    let made = std::thread::spawn(make);
    refs[2..2000].iter().for_each(|r| rename(&mut copy, *r));
    made.join().unwrap();
    refs[2000..3000].iter().for_each(|r| rename(&mut copy, *r));
    assert!(copy.own_table().is_none(), "it has one");
    assert_eq!(listed(&copy).values().filter(|i| i.name == "Changed").count(), 2999);
    assert_eq!(listed(&kept), before);
}

#[test]
fn ids_stay_unique_in_each_copy() {
    let mut dom = place(50);
    let root = dom.root_ref();
    let id = UniqueId::now().unwrap();
    let with_id = || InstanceBuilder::new("Part").with_property("UniqueId", id);
    let first = dom.insert(root, with_id());
    let mut copy = dom.clone();
    copy.destroy(first);
    let back = copy.insert(root, with_id());
    assert_eq!(copy.get_unique_id(back), Some(id));
    let second = dom.insert(root, with_id());
    assert_eq!(dom.get_unique_id(first), Some(id));
    assert_ne!(dom.get_unique_id(second), Some(id));
}

#[test]
fn finding_lists_as_walking_does() {
    let mut dom = place(5000);
    let root = dom.root_ref();
    let mut dice = Dice(9);
    // Move, remove and detach some, so siblings are not where they were made.
    for n in 0..400 {
        let all: Vec<Ref> = dom.descendants().map(|i| i.referent()).skip(1).collect();
        let one = all[dice.roll(all.len())];
        if dom.descendants_of(one).take(100).count() == 100 {
            continue;
        }
        match n % 4 {
            0 => dom.destroy(one),
            1 => dom.transfer_within(one, Ref::none()),
            _ => dom.transfer_within(one, root),
        }
    }
    for n in 0..60 {
        dom.insert(root, InstanceBuilder::new(if n % 2 == 0 { "Tool" } else { "Script" }).with_child(InstanceBuilder::new("Tool")));
    }
    let skipped = dom.root().children()[3];
    for class in ["Tool", "Sound", "DataModel", "Nothing"] {
        let is = |c: &str| c == class;
        let walked: Vec<Ref> = dom.descendants().filter(|i| is(&i.class)).map(|i| i.referent()).collect();
        assert_eq!(dom.find_classes(root, TreeOrder::ByLevel, &[], is), walked, "{class}");
        for order in [TreeOrder::DepthFirst, TreeOrder::DepthFirstBackwards, TreeOrder::ByLevel] {
            let mut walked = Vec::new();
            let mut queue = std::collections::VecDeque::from([root]);
            while let Some(r) = if order == TreeOrder::ByLevel { queue.pop_front() } else { queue.pop_back() } {
                if r == skipped {
                    continue;
                }
                let i = dom.get_by_ref(r).unwrap();
                if is(&i.class) {
                    walked.push(r);
                }
                let mut children = i.children().to_vec();
                if order == TreeOrder::DepthFirst {
                    children.reverse();
                }
                queue.extend(children);
            }
            assert_eq!(dom.find_classes(root, order, &[skipped], is), walked, "{class} {order:?}");
        }
    }
}

#[test]
fn a_copy_without_what_is_detached_or_skipped() {
    for count in [600, 45_000] {
        let mut dom = place(count);
        let root = dom.root_ref();
        let id = UniqueId::now().unwrap();
        let packages = InstanceBuilder::new("CorePackages").with_child(InstanceBuilder::new("ModuleScript").with_property("UniqueId", id));
        let packages = dom.insert(root, packages);
        let detached = dom.insert(root, InstanceBuilder::new("Model").with_child(InstanceBuilder::new("Part")));
        dom.transfer_within(detached, Ref::none());
        let whole = listed(&dom);
        let reachable = dom.clone_reachable();
        assert_eq!(reachable.len(), dom.descendants().count());
        assert!(reachable.get_by_ref(detached).is_none());
        let mut skipping = dom.clone_skipping_children_of(&["CorePackages"]);
        assert_eq!(skipping.len(), reachable.len() - 1);
        assert!(skipping.get_by_ref(packages).unwrap().children().is_empty());
        // Its id is free in the copy.
        let again = skipping.insert(root, InstanceBuilder::new("Folder").with_property("UniqueId", id));
        assert_eq!(skipping.get_unique_id(again), Some(id));
        assert_eq!(listed(&dom), whole);
    }
}
