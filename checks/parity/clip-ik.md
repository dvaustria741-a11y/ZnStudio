# Animation Clip Editor IK

Reference build is Windows Studio 0.750.0.7502041. The comparison covers the
physical drag path in the shipped AnimationClipEditor and its native
`Workspace:IKMoveTo` calls. The optional Body Part path gated by
`ACEUseIKControls` and `IKSolverValidateChain` is outside this comparison.

## Reproducing the measurement

Run [clip-ik.luau](clip-ik.luau) in the Studio edit-mode Command Bar in an
empty place. The cube trials print stiffness, X displacement and pitch after
one update. The remaining trials each create and remove a two-arm rig. Each row
prints the trial, update count and the poses of the torso, left hand, right
upper arm, right lower arm and right hand. Y positions are relative to 10
studs and angles are in degrees. All updates use the same world target.
Move adds (0, 0.5, -1) studs to the initial right hand position. Rotate
requests 45° about X at the initial position.

Run `cargo test --locked --lib anim_editor::ik::tests` from the app directory.
The numeric test compares the hand position, pitch and torso position at
updates 1, 5 and 20. It also checks that the pin stays fixed on every update.
The free trial is a diagnostic with both arms connected. The editor keeps
off-path limbs rigid, so that trial is excluded from the numeric test.

| Measurement | Update 1 | Update 5 | Update 20 |
| --- | ---: | ---: | ---: |
| Studio hand Z, torso pinned | -0.06135 | -0.27433 | -0.74795 |
| Rustudio hand Z, torso pinned | -0.06135033 | -0.27432990 | -0.74795276 |
| Studio hand Z, left hand pinned | -0.06406 | -0.28149 | -0.73409 |
| Rustudio hand Z, left hand pinned | -0.06406431 | -0.28149417 | -0.73408705 |
| Studio hand pitch, left hand pinned | 33.86° | 45.00° | 45.00° |
| Rustudio hand pitch, left hand pinned | 33.85689° | 44.99986° | 45.00001° |

The rotation trial leaves a small difference in torso Z at update 20.
Studio measured 0.01780 studs and Rustudio measured 0.01766. The regression
limits are 0.00002 studs per hand axis, 0.01° of pitch and 0.0002 studs per
torso axis. The measurements compare calls, so they do not establish matching
mouse event timing. Separate Rustudio tests cover viewport preview, keying on
release, undo, R15 foot planting, rig eligibility and upgraded attachments.

## Evidence for the implementation

Studio 0.750 applies a fresh drag relative to the current pose on each call.
For positive stiffness s, the solver uses compliance 1/min(s, 1) − 1.
The no-collision solve takes 16 iterations. An unconstrained unit cube moved
0.14854224 studs toward a one-stud target on the first call at 0.01,
consistent with 1 − 0.99^16.

The position solver uses a level-one mass exponent of 0.3, an angular
factor of 0.1 and a 3° orientation step. A unit cube targeting 45° X turned
0.47978° at 0.01 and 33.58465° at 0.7 on the first call.

- `RigIK.canUseIK` checks for authored constraints or a complete R15
  hierarchy with matching attachments. The latter can use temporary
  constraints and Body Part mode. The temporary set leaves the pelvis free.
- `pinForLimbMode` substitutes torso pins when posing a limb and foot pins
  when posing the torso. `ikDragStart` takes the union of the paths from the
  effector and pins to the root, excludes the effector from anchoring and
  leaves unrelated limbs rigid. `fixRigAttachments` aligns direct socket
  attachments using rest-pose directions.
- `DraggerSchema.TransformHandlesImplementation.updateDrag` applies a world
  delta to the initial effector frame. Both stiffness inputs are 0.01 for
  Move and 0.7 for Rotate, with no collisions.
- `endDrag`, `ikDragEnd` and `restoreParts` recover joint-local frames using
  `inverse(C0) * inverse(Part0) * Part1 * C1` and submit the keys together.
  Rustudio uses a private mechanism to avoid editing the live rig's joints.
