//! Instance:QueryDescendants reads Roblox's query selector language: class,
//! `.Tag`, `#Name`, `[prop op value]`, `[$attr]`, `[$attr op value]`, the
//! `>` / `>>` combinators (whitespace alone is not one), `,` lists and the
//! `:not()`, `:has()` and `:in-radius()` pseudo-classes, with the parser's
//! own error texts [verified: matches Roblox; the forms are those of the
//! Instance.QueryDescendants reference page].

use crate::runtime::{RunMode, Runtime, World};
use rbx_dom_weak::InstanceBuilder;
use rustudio_core::doc::Document;

fn run(src: &str) -> Vec<String> {
    let mut d = Document::new_place();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(s);
    rt.step(1.0 / 60.0);
    rt.leave().output.iter().map(|(_, t)| t.split("  —").next().unwrap_or("").to_string()).collect()
}

const TREE: &str = r#"
local root = Instance.new("Folder")
local function mk(cls, name, parent, tags, attrs)
    local i = Instance.new(cls)
    i.Name = name
    i.Parent = parent
    for _, t in tags or {} do i:AddTag(t) end
    for k, v in attrs or {} do i:SetAttribute(k, v) end
    return i
end
local car = mk("Model", "Car", root, {"Vehicle"}, {Speed = 10, Owner = "ann", Locked = false})
local seat = mk("VehicleSeat", "Seat", car, {"Seat"})
local body = mk("Part", "Body", car, {"Apple"})
body.CanCollide = false
body.Transparency = 0.5
local wheel = mk("MeshPart", "Wheel", body, {"Apple", "Round"})
mk("SpotLight", "Light", wheel)
local tree = mk("Model", "Tree", root, nil, {Speed = 3})
local trunk = mk("Part", "Trunk", tree)
seat.Position = Vector3.new(0, 0, 0)
body.Position = Vector3.new(3, 0, 0)
wheel.Position = Vector3.new(0, 10, 0)
trunk.Position = Vector3.new(100, 0, 0)
local function q(sel)
    local ok, r = pcall(root.QueryDescendants, root, sel)
    if not ok then return "ERR " .. tostring(r) end
    local t = {}
    for _, x in r do table.insert(t, x.Name) end
    table.sort(t)
    return table.concat(t, ",")
end
"#;

/// Every case prints `Q|<selector>|<result>`; returns the result per case.
fn cases(sels: &[&str]) -> Vec<String> {
    let mut src = TREE.to_string();
    for s in sels {
        src.push_str(&format!("print(\"Q|\" .. {s:?} .. \"|\" .. q({s:?}))\n"));
    }
    let out = run(&src);
    sels.iter()
        .map(|s| {
            let tag = format!("Q|{s}|");
            out.iter()
                .find_map(|l| l.strip_prefix(&tag).map(str::to_string))
                .unwrap_or_else(|| panic!("no result for {s:?}: {out:?}"))
        })
        .collect()
}

fn check(table: &[(&str, &str)]) {
    let sels: Vec<&str> = table.iter().map(|(s, _)| *s).collect();
    let got = cases(&sels);
    for ((sel, want), got) in table.iter().zip(got) {
        assert_eq!(got, *want, "QueryDescendants({sel:?})");
    }
}

#[test]
fn selectors_filter_by_class_tag_name_and_values() {
    check(&[
        ("Part", "Body,Trunk"),
        ("BasePart", "Body,Seat,Trunk,Wheel"),
        (".Apple", "Body,Wheel"),
        (".Apple.Round", "Wheel"),
        ("#Wheel", "Wheel"),
        ("[CanCollide = false]", "Body"),
        ("[Transparency >= 0.5]", "Body"),
        ("[Transparency<0.5]", "Seat,Trunk,Wheel"),
        ("[Name = Body]", "Body"),
        ("[Name = \"Body\"]", "Body"),
        ("[Material = Plastic]", "Body,Seat,Trunk,Wheel"),
        ("[ClassName = Part]", "Body,Trunk"),
        ("[ClassName = BasePart]", ""),
        ("[$Speed]", "Car,Tree"),
        ("[$Speed = 10]", "Car"),
        ("[$Speed > 5]", "Car"),
        ("[$Speed <= 3]", "Tree"),
        ("[$Locked]", "Car"),
        ("[$Locked = false]", "Car"),
        ("[$Owner = \"ann\"]", "Car"),
        ("Model.Vehicle[$Speed = 10][$Owner = ann]", "Car"),
        ("NoSuchClass", ""),
    ]);
}

#[test]
fn combinators_and_lists() {
    check(&[
        ("Model > .Apple", "Body"),
        ("Model >> .Apple", "Body,Wheel"),
        ("Model>.Apple>MeshPart", "Wheel"),
        ("> Model", "Car,Tree"),
        (">> SpotLight", "Light"),
        // Whitespace between filters is one compound, not a descendant step.
        ("Model .Apple", ""),
        ("Part .Apple", "Body"),
        ("BasePart.Apple, Model[$Speed = 3]", "Body,Tree,Wheel"),
        ("  #Seat ,#Trunk  ", "Seat,Trunk"),
    ]);
}

#[test]
fn pseudo_classes() {
    check(&[
        (":not(BasePart, SpotLight)", "Car,Tree"),
        (":not([$Speed])", "Body,Light,Seat,Trunk,Wheel"),
        (":not(Model > .Apple)", "Car,Light,Seat,Tree,Trunk,Wheel"),
        ("Model:has(> VehicleSeat)", "Car"),
        (":has(SpotLight)", "Body,Car,Wheel"),
        ("BasePart:has(> :not(SpotLight))", "Body"),
        ("BasePart:in-radius(5, #Seat)", "Body,Seat"),
        ("BasePart:in-radius(0, Model > .Apple)", "Body"),
    ]);
}

#[test]
fn errors_are_roblox_texts() {
    check(&[
        ("", "ERR Expected at least one combinator or a filter"),
        ("*", "ERR Expected at least one filter"),
        ("Model >", "ERR Expected at least one filter"),
        ("Part,", "ERR Expected at least one combinator or a filter"),
        ("Part)", "ERR Unexpected trailing character: ')'"),
        (":not(> Part)", "ERR Selector cannot start with a combinator here"),
        (":hover", "ERR Pseudo-class 'hover' filter is not supported"),
        ("Part::Foo", "ERR Pseudo-instance selectors are not allowed"),
        ("@Mobile", "ERR StyleQuery filters are not allowed"),
        (".", "ERR Expected identifier for a tag name"),
        ("[Name ~= x]", "ERR comparison operator expected after property name"),
        ("[Name = x", "ERR Expected ']' to complete a property filter"),
        ("[Name = \"a\\b\"]", "ERR String literal encountered an unsupported character: '\\'"),
        ("[Name = \"ab", "ERR Expected '\"' to complete a string literal"),
        ("[Name = ]", "ERR Expected a property value"),
        (":not Part", "ERR '(' expected after 'not'"),
        (":has(Part", "ERR Expected ')' to complete a 'has' filter"),
        ("Part:in-radius(5 #Seat)", "ERR ':in-radius' requires a comma after the radius, e.g. :in-radius(20, .SafeZone)"),
        ("[$Owner > a]", "ERR Attribute Owner of type string does not support ordered comparison"),
        ("[$Speed = abc]", "ERR Cannot compare numerical attribute Speed to a value 'abc'"),
        ("[CanCollide > 1]", "ERR Property CanCollide of type bool does not support ordered comparison"),
    ]);
}
