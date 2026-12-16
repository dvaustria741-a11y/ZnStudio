# Geometry parity

## Pathfinding

Path searches and occlusion checks share navigation tiles across workers.
Each tile holds 32 × 32 one-stud columns, including separate floors, headroom,
clearance and labels. The solver samples neighboring geometry when building
a tile so a wall across a tile boundary still affects clearance. Moving a
wall, changing a modifier or editing terrain can invalidate cached tiles.
Costs are evaluated separately for each request.

A clear, unweighted walk can skip the search. Other routes use eight-way
A* with jump, climb and link edges. When simplifying the route, the solver
checks crossed cells and preserves changes in traversal cost. A jump still
needs enough clearance between the sides of a doorway.

### Regression checks

Run the geometry suite from the repository root.

```sh
cargo test --locked -p rustudio-engine --features egui-wgpu/capture --lib geometry::
```

- A 2,999-stud route crosses an offset six-stud opening. A three-stud
  opening blocks a radius-two agent even with jumps enabled, and admits
  a radius-one agent. Closing the door updates occlusion checks.
- A 42° diagonal ramp is walkable and a 48° one is blocked. Tests also
  cover curved parts, wedges, scaled meshes and uneven terrain.
- A modifier on a model applies to each descendant part through folders.
  A direct modifier takes precedence over the nearest model's modifier.
  A labeled pass-through volume paints the floor underneath it.
- The wall detour fixture retains 16 waypoints at the default spacing.

### Limits

The 45° slope threshold is an estimate. Exact-fit doorways, slope boundaries
and nested modifier precedence still need comparison against Studio. Corner
placement and the timing of blocked-path events can also differ.

The shared cache holds up to 4,096 entries with an estimated 64 MiB budget.
A search stops at two million expansions or 128 MiB of referenced tile data.
The largest supported agent radius is 64 studs.
