//! A place reaching a client that is already running.
//!
//! Roblox's client makes its DataModel and starts its CoreScripts, and the
//! place replicates into it after. A client that waits for its place's copy
//! before it starts (`initial_streamed_client_cow`) can't do both at once, so
//! a local one starts on the services alone (`services_of`) while its server
//! loads, and takes the place in here when it comes.

use super::*;

/// `place`'s DataModel with its services and nothing in them: what a client
/// can start with before the server has the place loaded.
pub fn services_of(place: &Document) -> Document {
    let from = place.dom.root();
    let root = InstanceBuilder::empty()
        .with_class(from.class)
        .with_name("Game")
        .with_prop_map(from.properties.clone());
    let mut dom = WeakDom::new(root);
    let root = dom.root_ref();
    for &service in from.children() {
        if let Some(b) = service_of(&place.dom, service) {
            dom.insert(root, b);
        }
    }
    let mut services = Document::from_play_dom(dom, place.title.clone());
    services.path.clone_from(&place.path);
    services.cloud.clone_from(&place.cloud);
    services.ensure_services();
    // (what it adds inside them comes with the place)
    for service in services.dom.root().children().to_vec() {
        for child in services.dom.detach_children(service) {
            services.dom.destroy(child);
        }
    }
    services
}

/// Brings `place` (the host's filtered copy, as at a join) to a client that
/// started on `started`, whose instances `map` pairs with the client's. The
/// services and the local player become `place`'s, taking the values the
/// server gave them since; everything in them arrives as any later
/// replication does, in the server's order. A value a CoreScript wrote stays,
/// as it would had it come after the copy.
pub fn place_arrives(place: &Document, client: &Runtime, map: &mut RepMap, started: &Document, player: Ref) {
    let was = std::mem::take(map);
    map.for_player = Some(player);
    map.guest_direct_streaming = replicate_streaming::enabled(place);
    let mut ops = Vec::new();
    let (root, started_root) = (place.dom.root_ref(), started.dom.root_ref());
    take_over(place, client, map, started, &was, started_root, root, &mut ops);
    for &service in place.dom.root().children() {
        let Some(class) = place.class_of(service) else { continue };
        let Some(before) = started.find_child(started_root, &class) else {
            // (one the client made meanwhile is found by its class)
            ops.push(RepOp::Parent(service));
            continue;
        };
        take_over(place, client, map, started, &was, before, service, &mut ops);
        if !REPLICATED_SERVICES.contains(&class.as_str()) {
            continue;
        }
        let children = place.dom.get_by_ref(service).map(|i| i.children()).unwrap_or_default();
        for &child in children {
            if child == player {
                if let Some(local) = was.for_player {
                    take_over(place, client, map, started, &was, local, player, &mut ops);
                }
                let own = place.dom.get_by_ref(player).map(|i| i.children()).unwrap_or_default();
                ops.extend(own.iter().map(|&c| RepOp::Parent(c)));
            } else {
                ops.push(RepOp::Parent(child));
            }
        }
    }
    let queued = client.world_mut().map_or(0, |w| w.to_start.len());
    let created = apply(place, client, map, ops);
    note_server_humanoids(client, &created);
    playback::copies_arrived(&client.lua, &created);
    if let Some(mut w) = client.world_mut() {
        // (the join names the scripts to start, in the server's order)
        w.to_start.truncate(queued);
        w.character_writes.clear();
    }
    client.settle_tool_arrivals();
    map.joined = true;
}

/// `now` of the place is the instance `before` stood for: the client's copy
/// of it takes the values that differ.
#[allow(clippy::too_many_arguments)]
fn take_over(
    place: &Document,
    client: &Runtime,
    map: &mut RepMap,
    started: &Document,
    was: &RepMap,
    before: Ref,
    now: Ref,
    ops: &mut Vec<RepOp>,
) {
    let Some(&copy) = was.s2c.get(&before) else { return };
    map.link(now, copy);
    let (Some(old), Some(new)) = (started.dom.get_by_ref(before), place.dom.get_by_ref(now)) else { return };
    let Some(world) = client.world_mut() else { return };
    let Some(own) = world.d().dom.get_by_ref(copy) else { return };
    let mut cleared = Vec::new();
    for (key, value) in new.properties.iter() {
        let before = old.properties.get(key);
        if before == Some(value) || is_not_replicated_prop(&new.class, key.as_str()) {
            continue;
        }
        let empty = Variant::Ref(Ref::none());
        // (a Ref to what only the place has read nil here)
        let given = before.map(|v| if matches!(v, Variant::Ref(_)) { &empty } else { v });
        if own.properties.get(key) != given {
            continue;
        }
        match (key.as_str(), value) {
            ("Attributes", Variant::Attributes(attributes)) => {
                let had = match before {
                    Some(Variant::Attributes(a)) => Some(a),
                    _ => None,
                };
                let changed = attributes.iter().filter(|(n, v)| had.and_then(|h| h.get(n.as_str())) != Some(*v));
                let gone = had.into_iter().flat_map(|h| h.iter()).filter(|(n, _)| attributes.get(n.as_str()).is_none());
                ops.extend(changed.chain(gone).map(|(n, _)| RepOp::Attr(now, n.to_string())));
            }
            ("Tags", Variant::Tags(tags)) => {
                let had = match before {
                    Some(Variant::Tags(t)) => Some(t),
                    _ => None,
                };
                let is_in = |t: &str, tags: Option<&rbx_dom_weak::types::Tags>| tags.is_some_and(|l| l.iter().any(|x| x == t));
                let changed = tags.iter().filter(|t| !is_in(t, had));
                let gone = had.into_iter().flat_map(|h| h.iter()).filter(|t| !is_in(t, Some(tags)));
                ops.extend(changed.chain(gone).map(|t| RepOp::Tag(now, t.to_string())));
            }
            (name, _) => ops.push(RepOp::Prop(now, name.to_string())),
        }
    }
    for (key, value) in old.properties.iter() {
        if new.properties.get(key).is_none() && own.properties.get(key) == Some(value) {
            cleared.push(*key);
        }
    }
    let renamed = old.name != new.name;
    drop(world);
    for key in cleared {
        client.clear_replicated_prop(copy, key.as_str());
    }
    if renamed {
        ops.push(RepOp::Name(now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RunMode, World};
    use rbx_dom_weak::types::{Attributes, Tags};
    use std::collections::BTreeMap;

    fn enter(doc: Document) -> Runtime {
        let client = Runtime::new().unwrap();
        client.install_side().unwrap();
        let mut world = World::new(doc, RunMode::Play);
        world.side = crate::runtime::Side::Client;
        client.enter(world);
        client.bind_globals().unwrap();
        client
    }

    fn run(client: &Runtime, code: &str) {
        client.lua.load(code).set_name("=test").exec().unwrap();
        client.dispatch();
    }

    /// The edit document of a small place.
    fn place() -> Document {
        let mut d = Document::new_place();
        d.ensure_services();
        let root = d.dom.root_ref();
        let mut add = |service: &str, b: InstanceBuilder| {
            let parent = d.find_child(root, service).unwrap();
            d.dom.insert(parent, b)
        };
        let hull = InstanceBuilder::new("Part").with_name("Hull");
        let target = hull.referent();
        let car = InstanceBuilder::new("Model").with_name("Car").with_property("PrimaryPart", target).with_child(hull);
        add("Workspace", car);
        let shared = InstanceBuilder::new("ModuleScript").with_name("Shared").with_property("Source", "return 1");
        add("ReplicatedStorage", InstanceBuilder::new("Folder").with_name("Code").with_child(shared));
        add("ReplicatedStorage", InstanceBuilder::new("ObjectValue").with_name("Points").with_property("Value", target));
        add("StarterPlayer", InstanceBuilder::new("StarterCharacterScripts"));
        add("ServerStorage", InstanceBuilder::new("Folder").with_name("Secret"));
        d
    }

    /// The place as the host sends it: its server has run, a player is in it.
    fn sent(place: &Document) -> (Document, Ref) {
        let (mut doc, _) = place.clone_for_play_mapped("sent".into());
        let players = doc.find_child(doc.dom.root_ref(), "Players").unwrap();
        let gui = InstanceBuilder::new("PlayerGui").with_child(InstanceBuilder::new("ScreenGui").with_name("Menu"));
        let player = InstanceBuilder::new("Player").with_name("Me").with_property("UserId", 5i64).with_child(gui);
        let player = doc.dom.insert(players, player);
        (doc, player)
    }

    fn early(place: &Document) -> (Document, Runtime, RepMap) {
        let mut started = services_of(place);
        let players = started.find_child(started.dom.root_ref(), "Players").unwrap();
        let player = InstanceBuilder::new("Player").with_name("Me").with_property("UserId", 5i64);
        let player = started.dom.insert(players, player.with_child(InstanceBuilder::new("PlayerGui")));
        let (doc, map) = initial_streamed_client_cow(&mut started, player);
        (started, enter(doc), map)
    }

    /// Every instance by its path: its class and what it says, Refs as the
    /// path they lead to.
    fn listed(d: &Document) -> BTreeMap<String, Vec<String>> {
        let path = |r: Ref| d.dom.full_path_of(r, ".");
        let mut all: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for i in d.dom.descendants() {
            let mut says: Vec<String> = i
                .properties
                .iter()
                .map(|(k, v)| match v {
                    Variant::Ref(r) if r.is_some() => format!("{k} -> {}", path(*r)),
                    v => format!("{k} = {v:?}"),
                })
                .collect();
            says.sort();
            all.entry(path(i.referent())).or_default().push(format!("{} {says:?}", i.class));
        }
        all.values_mut().for_each(|v| v.sort());
        all
    }

    fn client_doc(client: &Runtime) -> BTreeMap<String, Vec<String>> {
        listed(client.world_mut().unwrap().d())
    }

    /// A client that started first ends with what one that waited for the
    /// place starts with, nothing of the server's own among it.
    #[test]
    fn a_place_arriving_late_is_the_place() {
        let edit = place();
        let (mut mirror, player) = sent(&edit);
        let (waited, _) = initial_streamed_client_cow(&mut mirror, player);
        let (started, client, mut map) = early(&edit);
        place_arrives(&mirror, &client, &mut map, &started, player);
        assert_eq!(client_doc(&client), listed(&waited));
        assert!(!client_doc(&client).keys().any(|path| path.contains("Secret")));
        // Each is paired, so what changes later finds it.
        for i in mirror.dom.descendants().filter(|i| waited.exists(i.referent())) {
            let copy = map.s2c.get(&i.referent()).copied();
            assert!(copy.is_some_and(|c| client.world_mut().unwrap().d().exists(c)), "{} has no copy", i.name);
        }
        assert!(map.joined);
    }

    /// What runs already holds the same services and player after, hears the
    /// place come in, and keeps what it wrote.
    #[test]
    fn running_scripts_see_the_place_arrive() {
        let edit = place();
        let (mut mirror, player) = sent(&edit);
        let root = mirror.dom.root_ref();
        let ws = mirror.workspace().unwrap();
        let starter = mirror.find_child(root, "StarterGui").unwrap();
        for (r, key, value) in [
            (ws, "Gravity", Variant::Float32(20.0)),
            (ws, "Attributes", Variant::Attributes(Attributes::new().with("Round", Variant::Float64(3.0)))),
            (ws, "Tags", Variant::Tags(Tags::from(vec!["Arena".to_string()]))),
            (starter, "ShowDevelopmentGui", Variant::Bool(false)),
            (player, "Neutral", Variant::Bool(false)),
        ] {
            mirror.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr(key), value);
        }
        let (started, client, mut map) = early(&edit);
        run(&client, "
            log = {}
            me = game.Players:FindFirstChild('Me')
            storage = game:GetService('ReplicatedStorage')
            assert(#storage:GetChildren() == 0 and workspace:FindFirstChild('Car') == nil)
            storage.ChildAdded:Connect(function(c) table.insert(log, c.Name) end)
            workspace:GetPropertyChangedSignal('Gravity'):Connect(function() table.insert(log, 'Gravity') end)
            task.spawn(function() table.insert(log, storage:WaitForChild('Points').Value.Name) end)
            game.StarterGui.ShowDevelopmentGui = true
            game.StarterGui.ScreenOrientation = Enum.ScreenOrientation.Portrait
        ");
        place_arrives(&mirror, &client, &mut map, &started, player);
        client.dispatch();
        client.resume_legacy(1.0 / 60.0);
        client.dispatch();
        run(&client, "
            table.sort(log)
            assert(table.concat(log, ' ') == 'Code Gravity Hull Points', table.concat(log, ' '))
            assert(workspace.Gravity == 20 and workspace:GetAttribute('Round') == 3 and workspace:HasTag('Arena'))
            assert(me == game.Players.Me and me.Neutral == false and me.PlayerGui:FindFirstChild('Menu'))
            assert(#game.Players:GetChildren() == 1 and #me:GetChildren() == 1)
            assert(game.StarterGui.ScreenOrientation == Enum.ScreenOrientation.Portrait)
        ");
    }

    /// Scripts of the place wait for the join to name them.
    #[test]
    fn an_arriving_place_starts_no_script() {
        let mut edit = place();
        let first = edit.find_child(edit.dom.root_ref(), "ReplicatedFirst").unwrap();
        edit.dom.insert(first, InstanceBuilder::new("LocalScript").with_property("Source", "started = true"));
        let (mirror, player) = sent(&edit);
        let (started, client, mut map) = early(&edit);
        place_arrives(&mirror, &client, &mut map, &started, player);
        client.dispatch();
        run(&client, "assert(started == nil and shared.started == nil)");
        assert!(client.world_mut().unwrap().to_start.is_empty());
    }
}
