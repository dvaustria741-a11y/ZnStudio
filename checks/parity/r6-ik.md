# R6 controls in the Clip Editor

This is a Rustudio extension for standard six-motor R6 characters. The
existing physical IK solver retains priority on rigs with authored constraints.

Open **IK** beside **Curves**, then choose **Enable IK**. Drag a cyan circle
in the camera plane or use the selected control's axis handles. The low torso
control moves the hips. **Plant feet** holds both targets within reach.
**Manual pins** lets the animator choose which parts stay in place when
moving the torso. With **Hand targets** enabled, pinning an arm holds its
hand target. Without it, arms follow the torso unless pinned.

## Blender reference

The reference rigs were measured in Blender 5.3.1. The editor reads no
Blender files at runtime.

- The default controls use a two-segment leg rig.
  `Armature` drives the export rig `__Rig`. Each lower leg has a two-bone IK
  constraint. Its target is parented to MasterControl, with a child pole
  and a −90° pole angle. The lower bone drives the single visible leg.
  The head inherits neck position and keeps its own orientation.
- The optional hand controls use a fixed shoulder and two virtual arm
  segments. The reference rig’s extra
  shoulder joint, spine, drivers and separate pole widgets are outside this
  implementation.

The geometry is listed in [the mechanics reference](../../).
The solver projects a bend direction onto the plane perpendicular to the
reach vector and uses the cosine rule for the lower segment angle. It
preserves the keyed orientation offset and clamps the distance to the
chain's reach. A standard R6 limb remains a single solid block.

## Verification

Starting at rest in Blender, lower the torso 0.5 studs or move the right
foot control up 0.5 studs. The right lower leg's X rotation changes by
about −0.514 radians. In the turned-foot trial, rotate the foot target 45°
about Blender Z and raise it 0.5 studs. The bend follows that heading.
Blender (X, Y, Z) maps to Roblox (X, Z, −Y).

Run `cargo test --locked --lib anim_editor::ik::tests::r6` from the app
directory. The tests also cover classic rotated hip frames, independent
pins, a level head during torso rotation, reach limits, toolbar activation,
direct dragging, clip evaluation and undo. Only standard joint transforms
are keyed on release. Playback interpolates the baked keys, so a foot may
drift between widely spaced poses.
