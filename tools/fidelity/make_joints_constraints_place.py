#!/usr/bin/env python3
"""Generates places/joints_constraints_lab.rbxlx: a comprehensive 7-bay Roblox
testing place covering every Attachment, Bone, rigid joint, weld, motor,
animation constraint, legacy rotating joint, surface joint pad, seat/vehicle
seat, mechanical constraint, mover constraint, legacy BodyMover, and
attachment-driven visual effect.

Run directly:
    python3 app/tools/fidelity/make_joints_constraints_place.py
"""
import math
import os
import xml.etree.ElementTree as ET
from xml.sax.saxutils import escape

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
OUT_PATH = os.path.join(REPO_ROOT, "places", "joints_constraints_lab.rbxlx")

SQUARE_TEX = "rbxasset://textures/particles/SquareParticle.png"
ARROW_TEX = "rbxasset://textures/ArrowCursor.png"

# ---------------------------------------------------------------------------
# Math helpers (3x3 row-major matrices matching Roblox CoordinateFrame R00..R22)
# ---------------------------------------------------------------------------
IDENT_R = (1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0)


def fmt(v):
    if abs(v) < 1e-7:
        return "0"
    return f"{float(v):.6g}"


def mat_mul(a, b):
    return (
        a[0] * b[0] + a[1] * b[3] + a[2] * b[6],
        a[0] * b[1] + a[1] * b[4] + a[2] * b[7],
        a[0] * b[2] + a[1] * b[5] + a[2] * b[8],
        a[3] * b[0] + a[4] * b[3] + a[5] * b[6],
        a[3] * b[1] + a[4] * b[4] + a[5] * b[7],
        a[3] * b[2] + a[4] * b[5] + a[5] * b[8],
        a[6] * b[0] + a[7] * b[3] + a[8] * b[6],
        a[6] * b[1] + a[7] * b[4] + a[8] * b[7],
        a[6] * b[2] + a[7] * b[5] + a[8] * b[8],
    )


def mat_transpose(a):
    return (a[0], a[3], a[6], a[1], a[4], a[7], a[2], a[5], a[8])


def mat_vec(a, v):
    return (
        a[0] * v[0] + a[1] * v[1] + a[2] * v[2],
        a[3] * v[0] + a[4] * v[1] + a[5] * v[2],
        a[6] * v[0] + a[7] * v[1] + a[8] * v[2],
    )


def rot_x(deg):
    r = math.radians(deg)
    c, s = math.cos(r), math.sin(r)
    return (1.0, 0.0, 0.0, 0.0, c, -s, 0.0, s, c)


def rot_y(deg):
    r = math.radians(deg)
    c, s = math.cos(r), math.sin(r)
    return (c, 0.0, s, 0.0, 1.0, 0.0, -s, 0.0, c)


def rot_z(deg):
    r = math.radians(deg)
    c, s = math.cos(r), math.sin(r)
    return (c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0)


def rot_euler(rx=0.0, ry=0.0, rz=0.0):
    return mat_mul(mat_mul(rot_y(ry), rot_x(rx)), rot_z(rz))


def mat_from_cols(x_col, y_col, z_col):
    return (
        x_col[0], y_col[0], z_col[0],
        x_col[1], y_col[1], z_col[1],
        x_col[2], y_col[2], z_col[2],
    )


def cf_mul(a, b):
    pa, ra = a
    pb, rb = b
    rpb = mat_vec(ra, pb)
    return ((pa[0] + rpb[0], pa[1] + rpb[1], pa[2] + rpb[2]), mat_mul(ra, rb))


def cf_inv(a):
    pa, ra = a
    rt = mat_transpose(ra)
    t = mat_vec(rt, pa)
    return ((-t[0], -t[1], -t[2]), rt)


def cf_look_at(eye, target):
    fx, fy, fz = target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]
    fl = math.sqrt(fx * fx + fy * fy + fz * fz) or 1.0
    fx, fy, fz = fx / fl, fy / fl, fz / fl
    zx, zy, zz = -fx, -fy, -fz
    # x = normalize(forward x (0, 1, 0)) = (-fz, 0, fx)
    xx, xy, xz = -fz, 0.0, fx
    xl = math.sqrt(xx * xx + xz * xz) or 1.0
    xx, xy, xz = xx / xl, 0.0, xz / xl
    # y = z x x
    yx = zy * xz - zz * xy
    yy = zz * xx - zx * xz
    yz = zx * xy - zy * xx
    return (eye, mat_from_cols((xx, xy, xz), (yx, yy, yz), (zx, zy, zz)))


# ---------------------------------------------------------------------------
# XML property & instance builders
# ---------------------------------------------------------------------------
def rgb_u32(r, g, b):
    return (0xFF << 24) | ((int(r) & 0xFF) << 16) | ((int(g) & 0xFF) << 8) | (int(b) & 0xFF)


def p_str(name, val):
    return f'<string name="{name}">{escape(str(val))}</string>'


def p_bool(name, val):
    return f'<bool name="{name}">{"true" if val else "false"}</bool>'


def p_int(name, val):
    return f'<int name="{name}">{int(val)}</int>'


def p_float(name, val):
    return f'<float name="{name}">{fmt(val)}</float>'


def p_token(name, val):
    return f'<token name="{name}">{int(val)}</token>'


def p_ref(name, ref):
    return f'<Ref name="{name}">{ref if ref else "null"}</Ref>'


def p_vec2(name, x, y):
    return f'<Vector2 name="{name}"><X>{fmt(x)}</X><Y>{fmt(y)}</Y></Vector2>'


def p_vec3(name, x, y, z):
    return f'<Vector3 name="{name}"><X>{fmt(x)}</X><Y>{fmt(y)}</Y><Z>{fmt(z)}</Z></Vector3>'


def p_cf(name, pos, r=IDENT_R):
    rr = "".join(f"<R{i // 3}{i % 3}>{fmt(v)}</R{i // 3}{i % 3}>" for i, v in enumerate(r))
    return (
        f'<CoordinateFrame name="{name}">'
        f"<X>{fmt(pos[0])}</X><Y>{fmt(pos[1])}</Y><Z>{fmt(pos[2])}</Z>{rr}</CoordinateFrame>"
    )


def p_color3(name, r, g, b):
    return f'<Color3 name="{name}"><R>{fmt(r)}</R><G>{fmt(g)}</G><B>{fmt(b)}</B></Color3>'


def p_color3u8(name, rgb):
    return f'<Color3uint8 name="{name}">{rgb_u32(*rgb)}</Color3uint8>'


def p_udim2(name, xs, xo, ys, yo):
    return (
        f'<UDim2 name="{name}"><XS>{fmt(xs)}</XS><XO>{int(xo)}</XO>'
        f"<YS>{fmt(ys)}</YS><YO>{int(yo)}</YO></UDim2>"
    )


def p_content(name, url):
    if url:
        return f'<Content name="{name}"><url>{escape(url)}</url></Content>'
    return f'<Content name="{name}"><null></null></Content>'


def p_nrange(name, lo, hi):
    return f'<NumberRange name="{name}">{fmt(lo)} {fmt(hi)} </NumberRange>'


def p_nseq(name, *kp):
    body = " ".join(f"{fmt(k[0])} {fmt(k[1])} {fmt(k[2] if len(k) > 2 else 0)}" for k in kp) + " "
    return f'<NumberSequence name="{name}">{body}</NumberSequence>'


def p_cseq(name, *kp):
    body = " ".join(f"{fmt(t)} {fmt(r)} {fmt(g)} {fmt(b)} 0" for t, r, g, b in kp) + " "
    return f'<ColorSequence name="{name}">{body}</ColorSequence>'


def p_protected(name, src):
    return f'<ProtectedString name="{name}">{escape(src)}</ProtectedString>'


class Builder:
    def __init__(self):
        self._next_id = 1
        self.station_counts = {}

    def ref(self):
        r = f"RBX{self._next_id:05d}"
        self._next_id += 1
        return r

    def item(self, cls, props, children="", referent=None):
        ref = referent or self.ref()
        props_xml = "".join(props)
        return ref, f'<Item class="{cls}" referent="{ref}"><Properties>{props_xml}</Properties>{children}</Item>'

    def folder(self, name, children=""):
        return self.item("Folder", [p_str("Name", name)], children)

    def model(self, name, children="", primary_ref=None):
        props = [p_str("Name", name)]
        if primary_ref:
            props.append(p_ref("PrimaryPart", primary_ref))
        return self.item("Model", props, children)

    def part(
        self,
        name,
        pos,
        size,
        color=(163, 162, 165),
        anchored=True,
        can_collide=True,
        r=IDENT_R,
        shape=1,
        material=272,
        transparency=0.0,
        massless=False,
        root_priority=0,
        surfaces=None,
        locked=False,
        extra_props=None,
        children="",
        cls="Part",
    ):
        # surfaces: dict of e.g. {"TopSurface": 3, "BottomSurface": 4}
        s_map = {
            "TopSurface": 0,
            "BottomSurface": 0,
            "FrontSurface": 0,
            "BackSurface": 0,
            "LeftSurface": 0,
            "RightSurface": 0,
        }
        if surfaces:
            s_map.update(surfaces)
        props = [
            p_str("Name", name),
            p_bool("Anchored", anchored),
            p_bool("CanCollide", can_collide),
            p_cf("CFrame", pos, r),
            p_vec3("size", *size),
            p_color3u8("Color3uint8", color),
            p_token("Material", material),
            p_float("Transparency", transparency),
        ]
        if cls == "Part":
            props.append(p_token("shape", shape))
        if massless:
            props.append(p_bool("Massless", True))
        if root_priority != 0:
            props.append(p_int("RootPriority", root_priority))
        if locked:
            props.append(p_bool("Locked", True))
        for k, v in s_map.items():
            props.append(p_token(k, v))
        if extra_props:
            props.extend(extra_props)
        return self.item(cls, props, children)

    def attachment(self, name, pos=(0, 0, 0), r=IDENT_R, visible=True, children="", cls="Attachment", extra_props=None):
        props = [
            p_str("Name", name),
            p_cf("CFrame", pos, r),
            p_bool("Visible", visible),
        ]
        if extra_props:
            props.extend(extra_props)
        return self.item(cls, props, children)

    def bone(self, name, pos=(0, 0, 0), r=IDENT_R, transform_pos=(0, 0, 0), transform_r=IDENT_R, visible=True, children=""):
        return self.attachment(
            name,
            pos=pos,
            r=r,
            visible=visible,
            children=children,
            cls="Bone",
            extra_props=[p_cf("Transform", transform_pos, transform_r)],
        )

    def surface_label(self, text, face=2, bg=(0.08, 0.10, 0.15), fg=(0.95, 0.97, 1.0), canvas=(640, 160), font=4):
        _, lbl = self.item(
            "TextLabel",
            [
                p_str("Name", "Label"),
                p_udim2("Size", 1, 0, 1, 0),
                p_udim2("Position", 0, 0, 0, 0),
                p_color3("BackgroundColor3", *bg),
                p_float("BackgroundTransparency", 0.0),
                p_int("BorderSizePixel", 0),
                p_str("Text", text),
                p_color3("TextColor3", *fg),
                p_bool("TextScaled", True),
                p_bool("TextWrapped", True),
                p_token("Font", font),
                p_token("TextXAlignment", 2),
                p_token("TextYAlignment", 1),
                p_float("TextSize", 36),
            ],
        )
        _, gui = self.item(
            "SurfaceGui",
            [
                p_str("Name", f"SignFace_{face}"),
                p_bool("Enabled", True),
                p_token("Face", face),
                p_vec2("CanvasSize", *canvas),
                p_token("SizingMode", 0),
                p_float("LightInfluence", 0.0),
                p_float("Brightness", 1.0),
                p_bool("AlwaysOnTop", False),
            ],
            lbl,
        )
        return gui

    def sign_board(self, name, pos, size, text, accent=(60, 140, 220), r=IDENT_R, double_sided=True, canvas=(720, 180)):
        bg = (accent[0] / 255.0 * 0.25 + 0.05, accent[1] / 255.0 * 0.25 + 0.05, accent[2] / 255.0 * 0.25 + 0.08)
        guis = self.surface_label(text, face=2, bg=bg, canvas=canvas)
        if double_sided:
            guis += self.surface_label(text, face=5, bg=bg, canvas=canvas)
        _, board = self.part(
            name,
            pos,
            size,
            color=accent,
            anchored=True,
            can_collide=False,
            r=r,
            material=272,
            children=guis,
        )
        return board

    def placard(self, text, x, z, y=1.3, width=8.0, height=1.6, accent=(70, 90, 120)):
        return self.sign_board(
            "Placard",
            (x, y, z),
            (width, height, 0.3),
            text,
            accent=accent,
            double_sided=True,
            canvas=(520, 110),
        )

    def bay_platform(self, title, subtitle, cx, cz, sx, sz, accent):
        parts = []
        # Raised deck flush on Y = 0..0.5
        _, deck = self.part("Platform", (cx, 0.25, cz), (sx, 0.5, sz), color=(52, 56, 66), anchored=True, material=816)
        parts.append(deck)
        # Colored trim strips along front and back edges
        _, trim_f = self.part("TrimFront", (cx, 0.55, cz + sz * 0.5 - 0.5), (sx, 0.12, 1.0), color=accent, anchored=True, can_collide=False, material=288)
        _, trim_b = self.part("TrimBack", (cx, 0.55, cz - sz * 0.5 + 0.5), (sx, 0.12, 1.0), color=accent, anchored=True, can_collide=False, material=288)
        parts.extend([trim_f, trim_b])
        # Elevated bay header arch at the back edge
        sign_z = cz - sz * 0.5 + 1.5
        sign_w = min(sx - 6.0, 56.0)
        _, post_l = self.part("SignPostL", (cx - sign_w * 0.48, 8.5, sign_z), (1.0, 16.0, 1.0), color=accent, anchored=True)
        _, post_r = self.part("SignPostR", (cx + sign_w * 0.48, 8.5, sign_z), (1.0, 16.0, 1.0), color=accent, anchored=True)
        banner = self.sign_board(
            "BayHeaderSign",
            (cx, 16.5, sign_z),
            (sign_w, 5.0, 0.6),
            f"{title}\n{subtitle}",
            accent=accent,
            double_sided=True,
            canvas=(1024, 180),
        )
        parts.extend([post_l, post_r, banner])
        return "".join(parts)

    def arena_pen(self, cx, cz, sx=14.0, sz=14.0, wall_h=2.0, y_base=0.5):
        """Low containment pen walls so moving blocks stay inside their station."""
        t = 0.5
        yc = y_base + wall_h * 0.5
        col = (72, 78, 92)
        walls = [
            self.part("WallN", (cx, yc, cz - sz * 0.5), (sx, wall_h, t), color=col, anchored=True)[1],
            self.part("WallS", (cx, yc, cz + sz * 0.5), (sx, wall_h, t), color=col, anchored=True)[1],
            self.part("WallW", (cx - sx * 0.5, yc, cz), (t, wall_h, sz), color=col, anchored=True)[1],
            self.part("WallE", (cx + sx * 0.5, yc, cz), (t, wall_h, sz), color=col, anchored=True)[1],
        ]
        return "".join(walls)

    def joint(self, cls, name, p0, p1, c0=((0, 0, 0), IDENT_R), c1=((0, 0, 0), IDENT_R), enabled=True, extra_props=None):
        props = [
            p_str("Name", name),
            p_cf("C0", c0[0], c0[1]),
            p_cf("C1", c1[0], c1[1]),
            p_bool("Enabled", enabled),
            p_ref("Part0", p0),
            p_ref("Part1", p1),
        ]
        if extra_props:
            props.extend(extra_props)
        return self.item(cls, props)

    def weld_constraint(self, name, p0_ref, p1_ref, p0_cf, p1_cf, enabled=True):
        cframe0 = cf_mul(cf_inv(p0_cf), p1_cf)
        state = 3 if enabled else 0
        return self.item(
            "WeldConstraint",
            [
                p_str("Name", name),
                p_cf("CFrame0", cframe0[0], cframe0[1]),
                p_ref("Part0Internal", p0_ref),
                p_ref("Part1Internal", p1_ref),
                p_int("State", state),
            ],
        )

    def constraint(self, cls, name, a0, a1=None, visible=True, color=1004, enabled=True, extra_props=None):
        props = [
            p_str("Name", name),
            p_ref("Attachment0", a0),
            p_ref("Attachment1", a1),
            p_bool("Enabled", enabled),
            p_bool("Visible", visible),
            p_int("Color", color),
        ]
        if extra_props:
            props.extend(extra_props)
        return self.item(cls, props)


# ---------------------------------------------------------------------------
# Bay 1 — Attachments & Bones
# ---------------------------------------------------------------------------
def build_bay1(b: Builder):
    accent = (46, 160, 110)
    cx, cz = -120.0, -60.0
    items = [b.bay_platform("BAY 01: ATTACHMENTS & BONES", "Standalone, Rotated, Nested, Bone Chains & Attachment-Hosted Visuals", cx, cz, 96.0, 62.0, accent)]
    stations = 0

    def station(name, x, z, label, content_xml):
        nonlocal stations
        stations += 1
        _, f = b.folder(name, b.placard(label, x, z + 5.0, accent=accent) + content_xml)
        items.append(f)

    # Row 1 (Z = -48): Attachments & Bones (6 stations)
    r1z = -48.0
    xs1 = [-156.0, -142.0, -128.0, -114.0, -100.0, -86.0]

    # 1. Visible=true
    _, a = b.attachment("VisibleAtt", (0, 2.5, 0), visible=True)
    _, p = b.part("Pillar", (xs1[0], 2.5, r1z), (3, 4, 3), color=(70, 165, 125), children=a)
    station("Att_VisibleTrue", xs1[0], r1z, "Attachment\nVisible = true", p)

    # 2. Visible=false
    _, a = b.attachment("HiddenAtt", (0, 2.5, 0), visible=False)
    _, p = b.part("Pillar", (xs1[1], 2.5, r1z), (3, 4, 3), color=(85, 100, 110), children=a)
    station("Att_VisibleFalse", xs1[1], r1z, "Attachment\nVisible = false (Control)", p)

    # 3. Rotated CFrame
    _, a = b.attachment("RotatedAtt", (0, 2.5, 0), r=rot_euler(20, 45, 30), visible=True)
    _, p = b.part("Pillar", (xs1[2], 2.5, r1z), (3, 4, 3), color=(75, 185, 130), children=a)
    station("Att_RotatedCFrame", xs1[2], r1z, "Attachment\nRotated CFrame (20,45,30)", p)

    # 4. Non-default Axis / SecondaryAxis (X=Up, Y=Back, Z=Right)
    r_axes = mat_from_cols((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), (1.0, 0.0, 0.0))
    _, a = b.attachment("CustomAxesAtt", (0, 2.5, 0), r=r_axes, visible=True)
    _, p = b.part("Pillar", (xs1[3], 2.5, r1z), (3, 4, 3), color=(65, 195, 155), children=a)
    station("Att_NonDefaultAxes", xs1[3], r1z, "Attachment\nAxis=(0,1,0) Sec=(0,0,1)", p)

    # 5. Nested Attachment inside Attachment inside Part
    _, deep = b.attachment("DeepAtt", (1.2, 0.8, 0.0), r=rot_z(45), visible=True)
    _, mid = b.attachment("InnerAtt", (0.0, 1.4, 0.8), r=rot_y(35), visible=True, children=deep)
    _, outer = b.attachment("OuterAtt", (0.0, 2.2, 0.0), r=rot_x(15), visible=True, children=mid)
    _, p = b.part("NestedHost", (xs1[4], 2.5, r1z), (3, 4, 3), color=(55, 175, 175), children=outer)
    station("Att_NestedChain", xs1[4], r1z, "Nested Attachments\nPart > Outer > Inner > Deep", p)

    # 6. Bone chain: BoneRoot -> BoneMid -> BoneTip -> ChildAttachment
    _, child_att = b.attachment("ChildAttachment", (0, 1.5, 0), r=rot_z(25), visible=True)
    _, b_tip = b.bone("BoneTip", (0, 2.0, 0), rot_z(-20), transform_pos=(0.2, 0.1, 0), transform_r=rot_x(15), visible=True, children=child_att)
    _, b_mid = b.bone("BoneMid", (0, 2.0, 0), rot_y(30), transform_pos=(0, 0.25, 0.15), transform_r=rot_z(20), visible=True, children=b_tip)
    _, b_root = b.bone("BoneRoot", (0, 2.2, 0), rot_x(10), transform_pos=(0.1, 0, -0.1), transform_r=rot_y(25), visible=True, children=b_mid)
    _, p = b.part("BoneHost", (xs1[5], 2.5, r1z), (3, 4, 3), color=(90, 200, 140), children=b_root)
    station("Bone_Chain", xs1[5], r1z, "Bone Chain\nRoot > Mid > Tip > Att", p)

    # Row 2 (Z = -72): Attachment-hosted Lights & Effects (5 stations)
    r2z = -72.0
    xs2 = [-152.0, -136.0, -120.0, -104.0, -88.0]

    # 7. PointLight on Attachment
    _, pl = b.item("PointLight", [
        p_str("Name", "AttPointLight"),
        p_float("Brightness", 3.0),
        p_float("Range", 16.0),
        p_color3("Color", 1.0, 0.85, 0.35),
        p_bool("Enabled", True),
        p_bool("Shadows", False),
    ])
    _, a = b.attachment("LightAtt", (0, 3.0, 0), visible=True, children=pl)
    _, p = b.part("LightPost", (xs2[0], 2.5, r2z), (2.5, 4, 2.5), color=(95, 95, 105), children=a)
    station("Att_PointLight", xs2[0], r2z, "Attachment-Hosted\nPointLight", p)

    # 8. SpotLight on Attachment + reflector wall
    _, sl = b.item("SpotLight", [
        p_str("Name", "AttSpotLight"),
        p_float("Brightness", 4.0),
        p_float("Range", 18.0),
        p_float("Angle", 65.0),
        p_token("Face", 5),  # Front (-Z)
        p_color3("Color", 0.25, 0.85, 1.0),
        p_bool("Enabled", True),
        p_bool("Shadows", False),
    ])
    _, a = b.attachment("SpotAtt", (0, 2.5, -0.5), visible=True, children=sl)
    _, p = b.part("SpotPost", (xs2[1], 2.5, r2z + 2.0), (2.5, 4, 2.5), color=(70, 90, 115), children=a)
    _, wall = b.part("ReflectorWall", (xs2[1], 4.5, r2z - 4.0), (7, 7, 0.6), color=(210, 215, 220))
    station("Att_SpotLight", xs2[1], r2z, "Attachment-Hosted\nSpotLight", p + wall)

    # 9. ParticleEmitter on Attachment
    _, pe = b.item("ParticleEmitter", [
        p_str("Name", "AttParticles"),
        p_content("Texture", SQUARE_TEX),
        p_bool("Enabled", True),
        p_float("Rate", 18.0),
        p_nrange("Lifetime", 1.4, 2.0),
        p_nrange("Speed", 3.5, 5.5),
        p_nrange("Rotation", 0.0, 360.0),
        p_nrange("RotSpeed", -45.0, 45.0),
        p_vec2("SpreadAngle", 20.0, 20.0),
        p_nseq("Size", (0.0, 0.5), (0.5, 0.8), (1.0, 0.1)),
        p_nseq("Squash", (0.0, 0.0), (1.0, 0.0)),
        p_nseq("Transparency", (0.0, 0.1), (0.8, 0.4), (1.0, 1.0)),
        p_cseq("Color", (0.0, 0.2, 1.0, 0.6), (0.5, 0.2, 0.8, 1.0), (1.0, 0.8, 0.3, 1.0)),
        p_float("LightEmission", 0.6),
        p_float("LightInfluence", 0.2),
        p_float("Brightness", 1.5),
    ])
    _, a = b.attachment("EmitterAtt", (0, 2.5, 0), visible=True, children=pe)
    _, p = b.part("EmitterPost", (xs2[2], 2.5, r2z), (2.5, 4, 2.5), color=(65, 130, 115), children=a)
    station("Att_ParticleEmitter", xs2[2], r2z, "Attachment-Hosted\nParticleEmitter", p)

    # 10. Beam between 2 Attachments
    a0_ref, a0 = b.attachment("BeamA0", (0, 2.2, 0), r=rot_z(90), visible=True)
    a1_ref, a1 = b.attachment("BeamA1", (0, 2.2, 0), r=rot_z(90), visible=True)
    _, bm = b.item("Beam", [
        p_str("Name", "CurvedBeam"),
        p_ref("Attachment0", a0_ref),
        p_ref("Attachment1", a1_ref),
        p_content("Texture", ARROW_TEX),
        p_float("Width0", 1.0),
        p_float("Width1", 2.0),
        p_float("CurveSize0", 3.5),
        p_float("CurveSize1", -3.5),
        p_bool("FaceCamera", True),
        p_int("Segments", 20),
        p_cseq("Color", (0.0, 0.1, 1.0, 0.8), (1.0, 1.0, 0.3, 0.5)),
        p_nseq("Transparency", (0.0, 0.0), (1.0, 0.2)),
        p_token("TextureMode", 1),
        p_float("TextureLength", 2.0),
        p_float("TextureSpeed", 1.2),
        p_float("LightEmission", 0.5),
        p_float("LightInfluence", 0.0),
        p_float("Brightness", 1.2),
    ])
    _, p0 = b.part("BeamPost0", (xs2[3] - 4.0, 2.5, r2z), (2, 4, 2), color=(55, 155, 145), children=a0 + bm)
    _, p1 = b.part("BeamPost1", (xs2[3] + 4.0, 2.5, r2z), (2, 4, 2), color=(155, 85, 145), children=a1)
    station("Att_Beam", xs2[3], r2z, "Attachment-Driven\nCurved Beam", p0 + p1)

    # 11. Trail on oscillating part between 2 Attachments
    t0_ref, t0 = b.attachment("TrailTop", (0, 1.3, 0), visible=True)
    t1_ref, t1 = b.attachment("TrailBottom", (0, -1.3, 0), visible=True)
    _, tr = b.item("Trail", [
        p_str("Name", "OscillatingTrail"),
        p_ref("Attachment0", t0_ref),
        p_ref("Attachment1", t1_ref),
        p_content("Texture", ""),
        p_bool("Enabled", True),
        p_float("Lifetime", 1.2),
        p_float("MinLength", 0.05),
        p_float("MaxLength", 0.0),
        p_cseq("Color", (0.0, 0.2, 1.0, 0.9), (1.0, 1.0, 0.2, 0.8)),
        p_nseq("Transparency", (0.0, 0.0), (1.0, 1.0)),
        p_nseq("WidthScale", (0.0, 1.0), (1.0, 0.3)),
        p_bool("FaceCamera", False),
        p_float("LightEmission", 0.4),
        p_float("LightInfluence", 0.0),
        p_float("Brightness", 1.3),
    ])
    _, mover = b.part("TrailMover", (xs2[4], 5.5, r2z), (0.8, 2.6, 0.8), color=(90, 235, 210), anchored=True, can_collide=False, material=288, children=t0 + t1 + tr)
    _, base = b.part("TrailBase", (xs2[4], 1.5, r2z), (8, 2, 2), color=(65, 80, 95))
    station("Att_Trail", xs2[4], r2z, "Attachment-Driven\nOscillating Trail", base + mover)

    b.station_counts["01_Attachments_And_Bones"] = stations
    return b.folder("01_Attachments_And_Bones", "".join(items))[1]


# ---------------------------------------------------------------------------
# Bay 2 — Rigid Joints & Welds
# ---------------------------------------------------------------------------
def build_bay2(b: Builder):
    accent = (60, 120, 215)
    cx, cz = 0.0, -60.0
    items = [b.bay_platform("BAY 02: RIGID JOINTS & WELDS", "Weld, ManualWeld, Snap, Glue, ManualGlue, WeldConstraint, RigidConstraint & RootPriority", cx, cz, 128.0, 62.0, accent)]
    stations = 0

    def station(name, x, z, label, content_xml):
        nonlocal stations
        stations += 1
        _, f = b.folder(name, b.placard(label, x, z + 5.5, width=9.5, accent=accent) + content_xml)
        items.append(f)

    # Row 1 (Z = -46): 9 individual rigid joint rigs
    r1z = -46.0
    xs1 = [-52.0 + i * 13.0 for i in range(9)]

    # 1. Weld with non-identity C0 and C1
    p0_cf = ((xs1[0], 2.5, r1z), IDENT_R)
    c0 = ((1.2, 4.5, 0.0), rot_y(25))
    c1 = ((0.0, -0.5, 0.0), rot_z(-15))
    p1_cf = cf_mul(cf_mul(p0_cf, c0), cf_inv(c1))
    p0_ref, p0_xml = b.part("Base", p0_cf[0], (3, 4, 3), color=(70, 110, 180), anchored=True)
    p1_ref, p1_xml = b.part("Satellite", p1_cf[0], (2.5, 2, 2.5), color=(110, 190, 255), anchored=False, r=p1_cf[1])
    _, j_xml = b.joint("Weld", "Weld_NonIdentity", p0_ref, p1_ref, c0=c0, c1=c1)
    station("Rig_Weld", xs1[0], r1z, "Weld\nNon-Identity C0 & C1", p0_xml + p1_xml + j_xml)

    # Helper for standard C0-offset rigid joints
    def std_joint_rig(st_name, cls, label, x, sat_color, extra=None):
        bp = (x, 2.5, r1z)
        sp = (x + 1.5, 7.5, r1z)
        r0, x0 = b.part("Base", bp, (3, 4, 3), color=(70, 110, 180), anchored=True)
        r1, x1 = b.part("Satellite", sp, (2.5, 2, 2.5), color=sat_color, anchored=False)
        _, jx = b.joint(cls, f"{cls}_Joint", r0, r1, c0=((1.5, 5.0, 0.0), IDENT_R), c1=((0, 0, 0), IDENT_R), extra_props=extra)
        station(st_name, x, r1z, label, x0 + x1 + jx)

    # 2. ManualWeld
    std_joint_rig("Rig_ManualWeld", "ManualWeld", "ManualWeld\nAnchored + Dynamic", xs1[1], (100, 210, 240))

    # 3. Snap
    std_joint_rig("Rig_Snap", "Snap", "Snap\nAnchored + Dynamic", xs1[2], (90, 225, 190))

    # 4. Glue (with F0..F3)
    glue_extra = [
        p_vec3("F0", -1, 0, -1),
        p_vec3("F1", 1, 0, -1),
        p_vec3("F2", 1, 0, 1),
        p_vec3("F3", -1, 0, 1),
    ]
    std_joint_rig("Rig_Glue", "Glue", "Glue (F0..F3)\nAnchored + Dynamic", xs1[3], (240, 210, 90), extra=glue_extra)

    # 5. ManualGlue
    std_joint_rig("Rig_ManualGlue", "ManualGlue", "ManualGlue\nAnchored + Dynamic", xs1[4], (245, 175, 85))

    # 6. WeldConstraint (Active: State=3)
    p0_cf = ((xs1[5], 2.5, r1z), IDENT_R)
    p1_cf = ((xs1[5] + 1.5, 7.5, r1z), rot_y(30))
    r0, x0 = b.part("Base", p0_cf[0], (3, 4, 3), color=(70, 110, 180), anchored=True)
    r1, x1 = b.part("Satellite", p1_cf[0], (2.5, 2, 2.5), color=(110, 240, 140), anchored=False, r=p1_cf[1])
    _, wc = b.weld_constraint("WeldConstraint_Active", r0, r1, p0_cf, p1_cf, enabled=True)
    station("Rig_WeldConstraint_Active", xs1[5], r1z, "WeldConstraint\nActive (State=3)", x0 + x1 + wc)

    # 7. WeldConstraint (Disabled control: State=0 -> Satellite drops on Play)
    p0_cf = ((xs1[6], 2.5, r1z), IDENT_R)
    p1_cf = ((xs1[6] + 1.8, 7.5, r1z), IDENT_R)
    r0, x0 = b.part("Base", p0_cf[0], (3, 4, 3), color=(70, 110, 180), anchored=True)
    r1, x1 = b.part("Satellite_Drops", p1_cf[0], (2.5, 2, 2.5), color=(235, 95, 95), anchored=False)
    _, wc = b.weld_constraint("WeldConstraint_Disabled", r0, r1, p0_cf, p1_cf, enabled=False)
    station("Rig_WeldConstraint_Disabled", xs1[6], r1z, "WeldConstraint\nDisabled Control (State=0)", x0 + x1 + wc)

    # 8. WeldConstraint (Anchored-to-Anchored control)
    p0_cf = ((xs1[7], 2.5, r1z), IDENT_R)
    p1_cf = ((xs1[7] + 1.5, 7.5, r1z), IDENT_R)
    r0, x0 = b.part("BaseA", p0_cf[0], (3, 4, 3), color=(90, 115, 160), anchored=True)
    r1, x1 = b.part("BaseB_Anchored", p1_cf[0], (2.5, 2, 2.5), color=(150, 165, 195), anchored=True)
    _, wc = b.weld_constraint("WeldConstraint_BothAnchored", r0, r1, p0_cf, p1_cf, enabled=True)
    station("Rig_WeldConstraint_Anchored", xs1[7], r1z, "WeldConstraint\nAnchored-to-Anchored", x0 + x1 + wc)

    # 9. RigidConstraint (direct Attachments)
    a0_ref, a0 = b.attachment("RigidA0", (0, 2.5, 0), visible=True)
    a1_ref, a1 = b.attachment("RigidA1", (-1.5, -2.5, 0), visible=True)
    _, rc = b.constraint("RigidConstraint", "RigidConstraint_Direct", a0_ref, a1_ref, visible=True, color=1019)
    _, x0 = b.part("Base", (xs1[8], 2.5, r1z), (3, 4, 3), color=(70, 110, 180), anchored=True, children=a0 + rc)
    _, x1 = b.part("Satellite", (xs1[8] + 1.5, 7.5, r1z), (2.5, 2, 2.5), color=(130, 230, 255), anchored=False, children=a1)
    station("Rig_RigidConstraint_Direct", xs1[8], r1z, "RigidConstraint\nDirect Attachments", x0 + x1)

    # Row 2 (Z = -74): Bone-nested RigidConstraint + 3 Assembly Root Priority test rigs
    r2z = -74.0
    xs2 = [-42.0, -14.0, 14.0, 42.0]

    # 10. RigidConstraint nested under Bone
    a0_ref, a0 = b.attachment("BoneEndAtt", (0, 1.5, 0), visible=True)
    _, b_tip = b.bone("BoneTip", (0, 1.5, 0), rot_z(-10), visible=True, children=a0)
    _, b_root = b.bone("BoneRoot", (0, 2.0, 0), rot_y(15), visible=True, children=b_tip)
    a1_ref, a1 = b.attachment("SatAtt", (0, -1.0, 0), visible=True)
    _, rc = b.constraint("RigidConstraint", "RigidConstraint_Bone", a0_ref, a1_ref, visible=True, color=1006)
    _, x0 = b.part("BoneBase", (xs2[0], 2.5, r2z), (3, 4, 3), color=(75, 115, 185), anchored=True, children=b_root + rc)
    _, x1 = b.part("BoneSatellite", (xs2[0] + 0.5, 8.5, r2z), (2.5, 2, 2.5), color=(185, 145, 255), anchored=False, children=a1)
    station("Rig_RigidConstraint_Bone", xs2[0], r2z, "RigidConstraint\nNested Under Bone", x0 + x1)

    # 11. Assembly Root Priority: Anchored small part welded to huge unanchored part
    p0_cf = ((xs2[1], 8.0, r2z), IDENT_R)
    p1_cf = ((xs2[1] + 4.0, 8.0, r2z), IDENT_R)
    r0, x0 = b.part("SmallAnchored", p0_cf[0], (1.2, 1.2, 1.2), color=(255, 80, 80), anchored=True)
    r1, x1 = b.part("HugeDynamic", p1_cf[0], (5.5, 4.0, 4.0), color=(90, 160, 230), anchored=False)
    _, wc = b.weld_constraint("Weld_AnchoredRoot", r0, r1, p0_cf, p1_cf, enabled=True)
    station("RootPriority_AnchoredSmallToHuge", xs2[1], r2z, "Root Priority 1\nSmall Anchored + Huge Dynamic", x0 + x1 + wc)

    # 12. Assembly Root Priority: High RootPriority small part welded to low RootPriority huge part
    p0_cf = ((xs2[2] - 3.5, 3.0, r2z), IDENT_R)
    p1_cf = ((xs2[2] + 1.0, 3.0, r2z), IDENT_R)
    r0, x0 = b.part("SmallHighPrio", p0_cf[0], (1.5, 1.5, 1.5), color=(255, 215, 65), anchored=False, root_priority=100)
    r1, x1 = b.part("HugeLowPrio", p1_cf[0], (5.5, 3.5, 3.5), color=(105, 135, 195), anchored=False, root_priority=-50)
    _, wc = b.weld_constraint("Weld_RootPriority", r0, r1, p0_cf, p1_cf, enabled=True)
    station("RootPriority_HighSmallToLowHuge", xs2[2], r2z, "Root Priority 2\nSmall Prio=100 + Huge Prio=-50", x0 + x1 + wc)

    # 13. Assembly Root Priority: Massless=true huge part welded to normal small part
    p0_cf = ((xs2[3] - 3.5, 3.0, r2z), IDENT_R)
    p1_cf = ((xs2[3] + 1.0, 3.0, r2z), IDENT_R)
    r0, x0 = b.part("SmallNormalMass", p0_cf[0], (1.6, 1.6, 1.6), color=(85, 235, 140), anchored=False, massless=False)
    r1, x1 = b.part("HugeMassless", p1_cf[0], (5.5, 3.5, 3.5), color=(175, 225, 245), anchored=False, massless=True, transparency=0.25)
    _, wc = b.weld_constraint("Weld_MasslessHuge", r0, r1, p0_cf, p1_cf, enabled=True)
    station("RootPriority_MasslessHugeToSmall", xs2[3], r2z, "Root Priority 3\nHuge Massless + Normal Small", x0 + x1 + wc)

    b.station_counts["02_Rigid_Joints_And_Welds"] = stations
    return b.folder("02_Rigid_Joints_And_Welds", "".join(items))[1]


# ---------------------------------------------------------------------------
# Bay 3 — Motors, AnimationConstraints, Legacy Rotating Joints & Surface Pads
# ---------------------------------------------------------------------------
def build_bay3(b: Builder):
    accent = (225, 165, 45)
    cx, cz = 128.0, -60.0
    items = [b.bay_platform("BAY 03: MOTORS, ANIM & SURFACE JOINTS", "Motor, Motor6D, AnimationConstraint, Rotate/V/P, VelocityMotor, SurfacePads & Seats", cx, cz, 114.0, 62.0, accent)]
    stations = 0

    def station(name, x, z, label, content_xml):
        nonlocal stations
        stations += 1
        _, f = b.folder(name, b.placard(label, x, z + 5.5, width=9.5, accent=accent) + content_xml)
        items.append(f)

    # Row 1 (Z = -46): 9 Motor / Anim / Legacy Rotating Joint stations
    r1z = -46.0
    xs1 = [80.0 + i * 12.0 for i in range(9)]

    # 1. Motor (DesiredAngle=1.57, MaxVelocity=0.05)
    r0, x0 = b.part("MotorBase", (xs1[0], 4.5, r1z), (2, 8, 2), color=(140, 110, 60), anchored=True)
    r1, x1 = b.part("MotorArm", (xs1[0] + 2.5, 7.5, r1z + 1.5), (5, 1, 1), color=(250, 200, 75), anchored=False, can_collide=False)
    _, j = b.joint("Motor", "Motor_Demo", r0, r1, c0=((0, 3.0, 1.5), IDENT_R), c1=((-2.5, 0, 0), IDENT_R), extra_props=[
        p_float("DesiredAngle", 1.570796),
        p_float("MaxVelocity", 0.05),
    ])
    station("Motor_DesiredAngle", xs1[0], r1z, "Motor\nDesiredAngle=1.57", x0 + x1 + j)

    # 2. Motor6D (DesiredAngle=3.14, MaxVelocity=0.05)
    r0, x0 = b.part("Motor6DBase", (xs1[1], 4.5, r1z), (2, 8, 2), color=(140, 110, 60), anchored=True)
    r1, x1 = b.part("Motor6DArm", (xs1[1] + 2.5, 7.5, r1z + 1.5), (5, 1, 1), color=(255, 170, 55), anchored=False, can_collide=False)
    _, j = b.joint("Motor6D", "Motor6D_Angle", r0, r1, c0=((0, 3.0, 1.5), IDENT_R), c1=((-2.5, 0, 0), IDENT_R), extra_props=[
        p_float("DesiredAngle", 3.141593),
        p_float("MaxVelocity", 0.05),
    ])
    station("Motor6D_DesiredAngle", xs1[1], r1z, "Motor6D\nDesiredAngle=3.14", x0 + x1 + j)

    # 3. Motor6D driven by Script via Transform
    r0, x0 = b.part("AnimM6DBase", (xs1[2], 4.5, r1z), (2, 8, 2), color=(140, 110, 60), anchored=True)
    r1, x1 = b.part("AnimM6DArm", (xs1[2] + 2.5, 7.5, r1z + 1.5), (5, 1, 1), color=(100, 235, 150), anchored=False, can_collide=False)
    _, j = b.joint("Motor6D", "AnimatedMotor6D", r0, r1, c0=((0, 3.0, 1.5), IDENT_R), c1=((-2.5, 0, 0), IDENT_R))
    station("Motor6D_TransformScript", xs1[2], r1z, "Motor6D\nScript-Driven Transform", x0 + x1 + j)

    # 4. AnimationConstraint (IsKinematic = true, Transform animated by Script)
    a0_ref, a0 = b.attachment("AC_Kin_A0", (0, 3.0, 1.5), visible=True)
    a1_ref, a1 = b.attachment("AC_Kin_A1", (-2.5, 0, 0), visible=True)
    _, ac_kin = b.constraint("AnimationConstraint", "KinematicAnimConstraint", a0_ref, a1_ref, visible=True, color=1020, extra_props=[
        p_bool("IsKinematic", True),
        p_float("MaxForce", 10000.0),
        p_float("MaxTorque", 10000.0),
    ])
    _, x0 = b.part("AC_KinBase", (xs1[3], 4.5, r1z), (2, 8, 2), color=(140, 110, 60), anchored=True, children=a0 + ac_kin)
    _, x1 = b.part("AC_KinArm", (xs1[3] + 2.5, 7.5, r1z + 1.5), (5, 1, 1), color=(85, 225, 245), anchored=False, can_collide=False, children=a1)
    station("AnimConstraint_Kinematic", xs1[3], r1z, "AnimationConstraint\nIsKinematic=true (Transform)", x0 + x1)

    # 5. AnimationConstraint (IsKinematic = false, physical spring mode)
    a0_ref, a0 = b.attachment("AC_Phys_A0", (0, 3.0, 1.5), visible=True)
    a1_ref, a1 = b.attachment("AC_Phys_A1", (-2.5, 0, 0), visible=True)
    _, ac_phys = b.constraint("AnimationConstraint", "PhysicalAnimConstraint", a0_ref, a1_ref, visible=True, color=1005, extra_props=[
        p_bool("IsKinematic", False),
        p_float("LinearStrength", 1200.0),
        p_float("LinearDamping", 40.0),
        p_float("AngularStrength", 800.0),
        p_float("AngularDamping", 30.0),
        p_float("MaxForce", 10000.0),
        p_float("MaxTorque", 10000.0),
    ])
    _, x0 = b.part("AC_PhysBase", (xs1[4], 4.5, r1z), (2, 8, 2), color=(140, 110, 60), anchored=True, children=a0 + ac_phys)
    _, x1 = b.part("AC_PhysArm", (xs1[4] + 2.0, 6.2, r1z + 1.5), (5, 1, 1), color=(255, 130, 95), anchored=False, can_collide=False, r=rot_z(-30), children=a1)
    station("AnimConstraint_Physical", xs1[4], r1z, "AnimationConstraint\nIsKinematic=false (Spring)", x0 + x1)

    # 6. Legacy Rotate (free spinning blade)
    r0, x0 = b.part("RotateHub", (xs1[5], 4.5, r1z), (2, 8, 2), color=(120, 105, 85), anchored=True)
    r1, x1 = b.part("RotateBlade", (xs1[5], 7.5, r1z + 1.5), (6, 0.8, 0.6), color=(235, 215, 120), anchored=False, can_collide=False)
    _, j = b.joint("Rotate", "Legacy_Rotate", r0, r1, c0=((0, 3.0, 1.5), IDENT_R), c1=((0, 0, 0), IDENT_R))
    station("Legacy_Rotate", xs1[5], r1z, "Legacy Rotate\nFree Spin", x0 + x1 + j)

    # 7. Legacy RotateV (continuous motor)
    r0, x0 = b.part("RotateVHub", (xs1[6], 4.5, r1z), (2, 8, 2), color=(120, 105, 85), anchored=True, surfaces={"BackSurface": 7}, extra_props=[p_float("BackParamB", 2.0)])
    r1, x1 = b.part("RotateVBlade", (xs1[6], 7.5, r1z + 1.5), (6, 0.8, 0.6), color=(255, 185, 80), anchored=False, can_collide=False)
    _, j = b.joint("RotateV", "Legacy_RotateV", r0, r1, c0=((0, 3.0, 1.5), IDENT_R), c1=((0, 0, 0), IDENT_R), extra_props=[p_float("BaseAngle", 0.0)])
    station("Legacy_RotateV", xs1[6], r1z, "Legacy RotateV\nContinuous Motor", x0 + x1 + j)

    # 8. Legacy RotateP (positional stepping motor)
    r0, x0 = b.part("RotatePHub", (xs1[7], 4.5, r1z), (2, 8, 2), color=(120, 105, 85), anchored=True, surfaces={"BackSurface": 8}, extra_props=[p_float("BackParamB", 1.5)])
    r1, x1 = b.part("RotatePArm", (xs1[7] + 2.5, 7.5, r1z + 1.5), (5, 0.8, 0.6), color=(255, 145, 70), anchored=False, can_collide=False)
    _, j = b.joint("RotateP", "Legacy_RotateP", r0, r1, c0=((0, 3.0, 1.5), IDENT_R), c1=((-2.5, 0, 0), IDENT_R), extra_props=[p_float("BaseAngle", 1.570796)])
    station("Legacy_RotateP", xs1[7], r1z, "Legacy RotateP\nBaseAngle=1.57", x0 + x1 + j)

    # 9. Legacy VelocityMotor
    r0, x0 = b.part("VelMotorHub", (xs1[8], 4.5, r1z), (2, 8, 2), color=(120, 105, 85), anchored=True)
    r1, x1 = b.part("VelMotorArm", (xs1[8] + 2.5, 7.5, r1z + 1.5), (5, 0.8, 0.6), color=(240, 110, 120), anchored=False, can_collide=False)
    _, j = b.joint("VelocityMotor", "Legacy_VelocityMotor", r0, r1, c0=((0, 3.0, 1.5), IDENT_R), c1=((-2.5, 0, 0), IDENT_R), extra_props=[
        p_float("DesiredAngle", 1.570796),
        p_float("MaxVelocity", 0.1),
        p_ref("Hole", None),
    ])
    station("Legacy_VelocityMotor", xs1[8], r1z, "Legacy VelocityMotor\nDesiredAngle=1.57", x0 + x1 + j)

    # Row 2 (Z = -74): SurfacePads Folder (8 touching pairs) + Seat + VehicleSeat
    r2z = -74.0
    pad_specs = [
        ("Pad_Studs_Inlet", 3, 4, "Studs +\nInlet", (215, 185, 85)),
        ("Pad_Weld_Smooth", 2, 0, "Weld +\nSmooth", (195, 155, 95)),
        ("Pad_Glue_Smooth", 1, 0, "Glue +\nSmooth", (225, 170, 110)),
        ("Pad_Hinge_Smooth", 6, 0, "Hinge +\nSmooth", (145, 200, 115)),
        ("Pad_Motor_Smooth", 7, 0, "Motor +\nSmooth", (115, 195, 195)),
        ("Pad_SteppingMotor_Smooth", 8, 0, "StepMotor +\nSmooth", (130, 165, 225)),
        ("Pad_Universal_Universal", 5, 5, "Universal +\nUniversal", (185, 135, 220)),
        ("Pad_Smooth_Smooth", 0, 0, "Smooth +\nSmooth (Ctrl)", (150, 150, 160)),
    ]
    pad_xmls = []
    for i, (pname, top_s, bot_s, lbl, col) in enumerate(pad_specs):
        px = 78.0 + i * 9.5
        _, bot = b.part("BottomPart", (px, 1.5, r2z), (3.5, 2.0, 3.5), color=(85, 90, 100), anchored=True, surfaces={"TopSurface": top_s})
        _, top = b.part("TopPart", (px, 3.5, r2z), (3.5, 2.0, 3.5), color=col, anchored=False, surfaces={"BottomSurface": bot_s})
        _, pf = b.folder(pname, b.placard(lbl, px, r2z + 4.5, width=8.0, accent=accent) + bot + top)
        pad_xmls.append(pf)
        stations += 1
    _, pads_folder = b.folder("SurfacePads", "".join(pad_xmls))
    items.append(pads_folder)

    # Standalone Seat
    sx = 160.0
    _, ped = b.part("SeatPedestal", (sx, 1.0, r2z), (4, 1, 4), color=(85, 90, 100), anchored=True)
    _, seat = b.part("DemoSeat", (sx, 2.0, r2z), (3.5, 1.0, 2.5), color=(70, 150, 220), anchored=True, cls="Seat", extra_props=[p_bool("Disabled", False)])
    station("Station_Seat", sx, r2z, "Seat\n(Anchored)", ped + seat)

    # VehicleSeat with 4 legacy Hinge wheels
    vx = 173.0
    vs_ref, vs_xml = b.part(
        "DemoVehicleSeat",
        (vx, 2.2, r2z),
        (4.0, 1.0, 6.0),
        color=(220, 75, 65),
        anchored=False,
        surfaces={"LeftSurface": 6, "RightSurface": 6},
        cls="VehicleSeat",
        extra_props=[
            p_float("MaxSpeed", 25.0),
            p_float("Torque", 12.0),
            p_float("TurnSpeed", 1.5),
            p_bool("HeadsUpDisplay", True),
            p_bool("Disabled", False),
        ],
    )
    wheels_xml = []
    wheel_coords = [
        ("Wheel_FL", -2.5, -2.0),
        ("Wheel_FR", 2.5, -2.0),
        ("Wheel_RL", -2.5, 2.0),
        ("Wheel_RR", 2.5, 2.0),
    ]
    for wname, dx, dz in wheel_coords:
        w_ref, w_xml = b.part(
            wname,
            (vx + dx, 2.2, r2z + dz),
            (1.0, 2.6, 2.6),
            color=(45, 48, 54),
            anchored=False,
            shape=2,  # Cylinder (axis along local X)
        )
        # Rotate joint matching the left/right Hinge contact (axle along X)
        _, wj = b.joint(
            "Rotate",
            f"Axle_{wname}",
            vs_ref,
            w_ref,
            c0=((dx, 0.0, dz), rot_y(90)),
            c1=((0.0, 0.0, 0.0), rot_y(90)),
        )
        wheels_xml.append(w_xml + wj)
    _, veh_model = b.model("VehicleSeatCar", vs_xml + "".join(wheels_xml), primary_ref=vs_ref)
    station("Station_VehicleSeat", vx, r2z, "VehicleSeat +\n4 Hinge Wheels", veh_model)

    b.station_counts["03_Motors_Anim_And_SurfaceJoints"] = stations
    return b.folder("03_Motors_Anim_And_SurfaceJoints", "".join(items))[1]


# ---------------------------------------------------------------------------
# Bay 4 — Mechanical Constraints (ALL concrete classes)
# ---------------------------------------------------------------------------
def build_bay4(b: Builder):
    accent = (215, 75, 85)
    cx, cz = -120.0, 50.0
    items = [b.bay_platform("BAY 04: MECHANICAL CONSTRAINTS", "All Concrete Mechanical Constraints (Visible=true, Distinct Colors + Hidden Controls)", cx, cz, 212.0, 126.0, accent)]
    stations = 0

    def station(name, x, z, label, content_xml):
        nonlocal stations
        stations += 1
        _, f = b.folder(name, b.placard(label, x, z + 8.0, width=11.0, accent=accent) + content_xml)
        items.append(f)

    # 4 clean rows of up to 8 stations, 24 studs apart horizontally, 28 studs between rows
    rows_z = [8.0, 36.0, 64.0, 92.0]
    cols_x = [-204.0 + i * 24.0 for i in range(8)]

    # --- ROW 1: HingeConstraint (4) + BallSocketConstraint (4) ---
    z = rows_z[0]

    # 1. Hinge: Free pendulum swing
    a0_r, a0 = b.attachment("HingeA0", (0, 0, 1.5), r=rot_y(90), visible=True)
    a1_r, a1 = b.attachment("HingeA1", (-3.5, 0, 0), r=rot_y(90), visible=True)
    _, c = b.constraint("HingeConstraint", "Hinge_Free", a0_r, a1_r, visible=True, color=1004, extra_props=[p_token("ActuatorType", 0)])
    _, p0 = b.part("Tower", (cols_x[0], 6.0, z), (2, 11, 2), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("PendulumBob", (cols_x[0] + 3.5, 6.0, z + 1.5), (4.5, 1.2, 1.2), color=(240, 90, 90), anchored=False, children=a1)
    station("Hinge_FreePendulum", cols_x[0], z, "HingeConstraint\nFree Pendulum", p0 + p1)

    # 2. Hinge: Motor
    a0_r, a0 = b.attachment("HingeA0", (0, 2.0, 1.5), r=rot_y(90), visible=True)
    a1_r, a1 = b.attachment("HingeA1", (0, 0, 0), r=rot_y(90), visible=True)
    _, c = b.constraint("HingeConstraint", "Hinge_Motor", a0_r, a1_r, visible=True, color=1005, extra_props=[
        p_token("ActuatorType", 1),
        p_float("AngularVelocity", 3.0),
        p_float("MotorMaxTorque", 50000.0),
        p_float("MotorMaxAcceleration", 500.0),
    ])
    _, p0 = b.part("Tower", (cols_x[1], 5.5, z), (2, 10, 2), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("RotorBar", (cols_x[1], 7.5, z + 1.5), (6.0, 1.0, 0.8), color=(255, 165, 65), anchored=False, children=a1)
    station("Hinge_Motor", cols_x[1], z, "HingeConstraint\nActuatorType = Motor", p0 + p1)

    # 3. Hinge: Servo (TargetAngle=60)
    a0_r, a0 = b.attachment("HingeA0", (0, 2.0, 1.5), r=rot_y(90), visible=True)
    a1_r, a1 = b.attachment("HingeA1", (-2.5, 0, 0), r=rot_y(90), visible=True)
    _, c = b.constraint("HingeConstraint", "Hinge_Servo", a0_r, a1_r, visible=True, color=1009, extra_props=[
        p_token("ActuatorType", 2),
        p_float("TargetAngle", 60.0),
        p_float("AngularSpeed", 5.0),
        p_float("AngularResponsiveness", 30.0),
        p_float("ServoMaxTorque", 50000.0),
    ])
    _, p0 = b.part("Tower", (cols_x[2], 5.5, z), (2, 10, 2), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("ServoArm", (cols_x[2] + 2.5, 7.5, z + 1.5), (5.0, 1.0, 0.8), color=(255, 230, 80), anchored=False, children=a1)
    station("Hinge_Servo", cols_x[2], z, "HingeConstraint\nServo TargetAngle=60", p0 + p1)

    # 4. Hinge: LimitsEnabled (-30..45, Restitution=0.5)
    a0_r, a0 = b.attachment("HingeA0", (0, 3.0, 1.5), r=rot_y(90), visible=True)
    a1_r, a1 = b.attachment("HingeA1", (0, 2.5, 0), r=rot_y(90), visible=True)
    _, c = b.constraint("HingeConstraint", "Hinge_Limits", a0_r, a1_r, visible=True, color=1020, extra_props=[
        p_bool("LimitsEnabled", True),
        p_float("LowerAngle", -30.0),
        p_float("UpperAngle", 45.0),
        p_float("Restitution", 0.5),
    ])
    _, p0 = b.part("Tower", (cols_x[3], 6.0, z), (2, 11, 2), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("LimitArm", (cols_x[3] + 1.5, 7.0, z + 1.5), (1.0, 5.0, 0.8), color=(95, 230, 115), anchored=False, r=rot_z(35), children=a1)
    station("Hinge_Limits", cols_x[3], z, "HingeConstraint\nLimits [-30,45] Rest=0.5", p0 + p1)

    # 5. BallSocket: 3-link hanging pendulum chain
    top_a, top_ax = b.attachment("ChainTopA", (0, -0.5, 0), r=rot_z(-90), visible=True)
    l1_top, l1_topx = b.attachment("L1Top", (0, 1.4, 0), r=rot_z(-90), visible=True)
    l1_bot, l1_botx = b.attachment("L1Bot", (0, -1.4, 0), r=rot_z(-90), visible=True)
    l2_top, l2_topx = b.attachment("L2Top", (0, 1.4, 0), r=rot_z(-90), visible=True)
    l2_bot, l2_botx = b.attachment("L2Bot", (0, -1.4, 0), r=rot_z(-90), visible=True)
    l3_top, l3_topx = b.attachment("L3Top", (0, 1.4, 0), r=rot_z(-90), visible=True)
    _, bs1 = b.constraint("BallSocketConstraint", "BS_Link1", top_a, l1_top, visible=True, color=1019)
    _, bs2 = b.constraint("BallSocketConstraint", "BS_Link2", l1_bot, l2_top, visible=True, color=1019)
    _, bs3 = b.constraint("BallSocketConstraint", "BS_Link3", l2_bot, l3_top, visible=True, color=1019)
    _, anchor = b.part("ChainAnchor", (cols_x[4], 13.0, z), (3, 1, 3), color=(90, 95, 105), anchored=True, children=top_ax + bs1 + bs2 + bs3)
    _, link1 = b.part("Link1", (cols_x[4] + 0.8, 11.1, z), (1.0, 2.8, 1.0), color=(90, 225, 240), anchored=False, children=l1_topx + l1_botx)
    _, link2 = b.part("Link2", (cols_x[4] + 1.8, 8.3, z), (1.0, 2.8, 1.0), color=(70, 195, 235), anchored=False, children=l2_topx + l2_botx)
    _, link3 = b.part("Link3", (cols_x[4] + 3.0, 5.5, z), (1.4, 2.8, 1.4), color=(55, 155, 230), anchored=False, children=l3_topx)
    station("BallSocket_Chain", cols_x[4], z, "BallSocketConstraint\n3-Link Hanging Chain", anchor + link1 + link2 + link3)

    # 6. BallSocket: Cone limits (UpperAngle=35)
    a0_r, a0 = b.attachment("BSA0", (0, -0.6, 0), r=rot_z(-90), visible=True)
    a1_r, a1 = b.attachment("BSA1", (0, 2.5, 0), r=rot_z(-90), visible=True)
    _, c = b.constraint("BallSocketConstraint", "BS_Cone", a0_r, a1_r, visible=True, color=1010, extra_props=[
        p_bool("LimitsEnabled", True),
        p_float("UpperAngle", 35.0),
        p_float("Restitution", 0.3),
    ])
    _, p0 = b.part("Anchor", (cols_x[5], 11.5, z), (3, 1.2, 3), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("ConeBob", (cols_x[5] + 2.0, 8.8, z), (1.2, 5.0, 1.2), color=(90, 130, 250), anchored=False, r=rot_z(28), children=a1)
    station("BallSocket_ConeLimits", cols_x[5], z, "BallSocketConstraint\nCone UpperAngle=35", p0 + p1)

    # 7. BallSocket: Twist limits (-30..30)
    a0_r, a0 = b.attachment("BSA0", (0, -0.6, 0), r=rot_z(-90), visible=True)
    a1_r, a1 = b.attachment("BSA1", (0, 2.0, 0), r=rot_z(-90), visible=True)
    _, c = b.constraint("BallSocketConstraint", "BS_Twist", a0_r, a1_r, visible=True, color=1006, extra_props=[
        p_bool("LimitsEnabled", True),
        p_float("UpperAngle", 45.0),
        p_bool("TwistLimitsEnabled", True),
        p_float("TwistLowerAngle", -30.0),
        p_float("TwistUpperAngle", 30.0),
    ])
    _, p0 = b.part("Anchor", (cols_x[6], 11.5, z), (3, 1.2, 3), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("TwistBar", (cols_x[6], 8.9, z), (4.5, 4.0, 1.0), color=(185, 130, 255), anchored=False, r=rot_y(25), children=a1)
    station("BallSocket_TwistLimits", cols_x[6], z, "BallSocketConstraint\nTwist [-30, 30]", p0 + p1)

    # 8. BallSocket: MaxFrictionTorque=50
    a0_r, a0 = b.attachment("BSA0", (0, -0.6, 0), r=rot_z(-90), visible=True)
    a1_r, a1 = b.attachment("BSA1", (0, 2.5, 0), r=rot_z(-90), visible=True)
    _, c = b.constraint("BallSocketConstraint", "BS_Friction", a0_r, a1_r, visible=True, color=1032, extra_props=[
        p_float("MaxFrictionTorque", 50.0),
    ])
    _, p0 = b.part("Anchor", (cols_x[7], 11.5, z), (3, 1.2, 3), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("FrictionBob", (cols_x[7] + 2.2, 9.0, z), (1.2, 5.0, 1.2), color=(255, 105, 195), anchored=False, r=rot_z(35), children=a1)
    station("BallSocket_Friction", cols_x[7], z, "BallSocketConstraint\nMaxFrictionTorque=50", p0 + p1)

    # --- ROW 2: PrismaticConstraint (4) + CylindricalConstraint (3) + UniversalConstraint (1) ---
    z = rows_z[1]

    # 9. Prismatic: Free slide on tilted rail
    tilt_r = rot_z(-22)
    a0_r, a0 = b.attachment("PrisA0", (0, 1.5, 0), r=IDENT_R, visible=True)
    a1_r, a1 = b.attachment("PrisA1", (0, 0, 0), r=IDENT_R, visible=True)
    _, c = b.constraint("PrismaticConstraint", "Pris_Free", a0_r, a1_r, visible=True, color=1004, extra_props=[
        p_token("ActuatorType", 0),
        p_bool("LimitsEnabled", True),
        p_float("LowerLimit", -4.0),
        p_float("UpperLimit", 4.0),
        p_float("Restitution", 0.3),
    ])
    _, rail = b.part("TiltedRail", (cols_x[0], 5.5, z), (10.0, 0.8, 1.5), color=(90, 95, 105), anchored=True, r=tilt_r, children=a0 + c)
    s_cf = cf_mul(((cols_x[0], 5.5, z), tilt_r), ((-2.5, 1.5, 0), IDENT_R))
    _, slider = b.part("Slider", s_cf[0], (2.0, 1.5, 2.0), color=(240, 95, 95), anchored=False, r=s_cf[1], children=a1)
    station("Prismatic_FreeTilted", cols_x[0], z, "PrismaticConstraint\nFree Slide (Tilted)", rail + slider)

    # 10. Prismatic: Linear Motor
    a0_r, a0 = b.attachment("PrisA0", (0, 1.5, 0), visible=True)
    a1_r, a1 = b.attachment("PrisA1", (0, 0, 0), visible=True)
    _, c = b.constraint("PrismaticConstraint", "Pris_Motor", a0_r, a1_r, visible=True, color=1005, extra_props=[
        p_token("ActuatorType", 1),
        p_float("Velocity", 3.5),
        p_float("MotorMaxForce", 20000.0),
        p_bool("LimitsEnabled", True),
        p_float("LowerLimit", -4.0),
        p_float("UpperLimit", 4.0),
    ])
    _, rail = b.part("Rail", (cols_x[1], 4.5, z), (10.0, 0.8, 1.5), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, slider = b.part("MotorCarriage", (cols_x[1] - 3.0, 6.0, z), (2.0, 1.5, 2.0), color=(255, 175, 65), anchored=False, children=a1)
    station("Prismatic_Motor", cols_x[1], z, "PrismaticConstraint\nLinear Motor", rail + slider)

    # 11. Prismatic: Linear Servo (TargetPosition=4)
    a0_r, a0 = b.attachment("PrisA0", (0, 1.5, 0), visible=True)
    a1_r, a1 = b.attachment("PrisA1", (0, 0, 0), visible=True)
    _, c = b.constraint("PrismaticConstraint", "Pris_Servo", a0_r, a1_r, visible=True, color=1009, extra_props=[
        p_token("ActuatorType", 2),
        p_float("TargetPosition", 4.0),
        p_float("Speed", 8.0),
        p_float("LinearResponsiveness", 30.0),
        p_float("ServoMaxForce", 50000.0),
    ])
    _, rail = b.part("Rail", (cols_x[2], 4.5, z), (11.0, 0.8, 1.5), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, slider = b.part("ServoCarriage", (cols_x[2] - 2.0, 6.0, z), (2.0, 1.5, 2.0), color=(255, 235, 75), anchored=False, children=a1)
    station("Prismatic_Servo", cols_x[2], z, "PrismaticConstraint\nServo TargetPos=4", rail + slider)

    # 12. Prismatic: Vertical Limits (-3..3, Restitution=0.5)
    a0_r, a0 = b.attachment("PrisA0", (0, 0, 1.8), r=rot_z(90), visible=True)
    a1_r, a1 = b.attachment("PrisA1", (0, 0, 0), r=rot_z(90), visible=True)
    _, c = b.constraint("PrismaticConstraint", "Pris_Limits", a0_r, a1_r, visible=True, color=1020, extra_props=[
        p_bool("LimitsEnabled", True),
        p_float("LowerLimit", -3.0),
        p_float("UpperLimit", 3.0),
        p_float("Restitution", 0.5),
    ])
    _, rail = b.part("VertRail", (cols_x[3], 6.5, z), (1.2, 9.0, 1.2), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, slider = b.part("DropWeight", (cols_x[3], 9.0, z + 1.8), (2.2, 1.5, 2.2), color=(95, 235, 115), anchored=False, children=a1)
    station("Prismatic_Limits", cols_x[3], z, "PrismaticConstraint\nLimits [-3,3] Rest=0.5", rail + slider)

    # 13. Cylindrical: Linear + Angular Motor
    a0_r, a0 = b.attachment("CylA0", (0, 0, 0), r=rot_z(90), visible=True)
    a1_r, a1 = b.attachment("CylA1", (0, 0, 0), r=rot_z(90), visible=True)
    _, c = b.constraint("CylindricalConstraint", "Cyl_Motor", a0_r, a1_r, visible=True, color=1019, extra_props=[
        p_token("ActuatorType", 1),
        p_float("Velocity", 1.5),
        p_float("MotorMaxForce", 25000.0),
        p_bool("LimitsEnabled", True),
        p_float("LowerLimit", -3.0),
        p_float("UpperLimit", 3.0),
        p_token("AngularActuatorType", 1),
        p_float("AngularVelocity", 4.0),
        p_float("MotorMaxTorque", 25000.0),
    ])
    _, shaft = b.part("Shaft", (cols_x[4], 6.5, z), (0.8, 9.0, 0.8), color=(90, 95, 105), anchored=True, can_collide=False, children=a0 + c)
    _, collar = b.part("Collar", (cols_x[4], 5.0, z), (4.0, 1.4, 1.4), color=(85, 225, 245), anchored=False, can_collide=False, children=a1)
    station("Cylindrical_Motor", cols_x[4], z, "CylindricalConstraint\nLin + Ang Motor", shaft + collar)

    # 14. Cylindrical: Linear + Angular Servo with InclinationAngle=25, RotationAxisVisible=true
    a0_r, a0 = b.attachment("CylA0", (0, 0, 0), r=rot_z(90), visible=True)
    a1_r, a1 = b.attachment("CylA1", (0, 0, 0), r=rot_z(90), visible=True)
    _, c = b.constraint("CylindricalConstraint", "Cyl_ServoInclined", a0_r, a1_r, visible=True, color=1010, extra_props=[
        p_token("ActuatorType", 2),
        p_float("TargetPosition", 2.0),
        p_float("Speed", 6.0),
        p_float("LinearResponsiveness", 30.0),
        p_float("ServoMaxForce", 40000.0),
        p_token("AngularActuatorType", 2),
        p_float("TargetAngle", 75.0),
        p_float("AngularSpeed", 6.0),
        p_float("AngularResponsiveness", 30.0),
        p_float("ServoMaxTorque", 40000.0),
        p_float("InclinationAngle", 25.0),
        p_bool("RotationAxisVisible", True),
    ])
    _, shaft = b.part("Shaft", (cols_x[5], 6.5, z), (0.8, 9.0, 0.8), color=(90, 95, 105), anchored=True, can_collide=False, children=a0 + c)
    _, collar = b.part("InclinedCollar", (cols_x[5], 5.0, z), (4.2, 1.4, 1.4), color=(95, 140, 255), anchored=False, can_collide=False, children=a1)
    station("Cylindrical_ServoInclined", cols_x[5], z, "CylindricalConstraint\nServo Inclination=25", shaft + collar)

    # 15. Cylindrical: Linear + Angular Limits
    a0_r, a0 = b.attachment("CylA0", (0, 0, 0), r=rot_z(90), visible=True)
    a1_r, a1 = b.attachment("CylA1", (0, 0, 0), r=rot_z(90), visible=True)
    _, c = b.constraint("CylindricalConstraint", "Cyl_Limits", a0_r, a1_r, visible=True, color=1006, extra_props=[
        p_bool("LimitsEnabled", True),
        p_float("LowerLimit", -2.5),
        p_float("UpperLimit", 2.5),
        p_bool("AngularLimitsEnabled", True),
        p_float("LowerAngle", -60.0),
        p_float("UpperAngle", 60.0),
        p_float("Restitution", 0.3),
        p_float("AngularRestitution", 0.3),
    ])
    _, shaft = b.part("Shaft", (cols_x[6], 6.5, z), (0.8, 9.0, 0.8), color=(90, 95, 105), anchored=True, can_collide=False, children=a0 + c)
    _, collar = b.part("LimitCollar", (cols_x[6], 8.0, z), (4.0, 1.4, 1.4), color=(185, 130, 255), anchored=False, can_collide=False, r=rot_y(40), children=a1)
    station("Cylindrical_Limits", cols_x[6], z, "CylindricalConstraint\nLinear + Angular Limits", shaft + collar)

    # 16. UniversalConstraint: Free + Limited pair
    a0_r, a0 = b.attachment("UnivA0", (0, -0.6, 0), r=rot_z(-90), visible=True)
    a1_r, a1 = b.attachment("UnivA1", (0, 2.2, 0), r=rot_z(-90), visible=True)
    _, c_free = b.constraint("UniversalConstraint", "Universal_Free", a0_r, a1_r, visible=True, color=1032, extra_props=[p_bool("LimitsEnabled", False)])
    _, p0 = b.part("BaseFree", (cols_x[7] - 3.0, 10.5, z), (2.2, 1.2, 2.2), color=(90, 95, 105), anchored=True, children=a0 + c_free)
    _, p1 = b.part("ShaftFree", (cols_x[7] - 2.0, 7.8, z), (1.0, 4.4, 1.0), color=(255, 115, 195), anchored=False, r=rot_z(25), children=a1)

    b0_r, b0 = b.attachment("UnivB0", (0, -0.6, 0), r=rot_z(-90), visible=True)
    b1_r, b1 = b.attachment("UnivB1", (0, 2.2, 0), r=rot_z(-90), visible=True)
    _, c_lim = b.constraint("UniversalConstraint", "Universal_Limited", b0_r, b1_r, visible=True, color=1015, extra_props=[
        p_bool("LimitsEnabled", True),
        p_float("MaxAngle", 45.0),
        p_float("Restitution", 0.3),
    ])
    _, q0 = b.part("BaseLim", (cols_x[7] + 3.0, 10.5, z), (2.2, 1.2, 2.2), color=(90, 95, 105), anchored=True, children=b0 + c_lim)
    _, q1 = b.part("ShaftLim", (cols_x[7] + 4.2, 7.8, z), (1.0, 4.4, 1.0), color=(205, 95, 225), anchored=False, r=rot_z(35), children=b1)
    station("Universal_FreeAndLimits", cols_x[7], z, "UniversalConstraint\nFree + MaxAngle=45", p0 + p1 + q0 + q1)

    # --- ROW 3: PlaneConstraint + Legacy Plane + Rod (2) + Rope (2) + Spring (2) ---
    z = rows_z[2]
    plane_r = rot_z(-25)

    # 17. PlaneConstraint on tilted plane (X axis is plane normal -> rotate +90 Z so local X is along ramp normal!)
    norm_r = rot_z(90)
    a0_r, a0 = b.attachment("PlaneA0", (0, 1.2, 0), r=norm_r, visible=True)
    a1_r, a1 = b.attachment("PlaneA1", (0, 0, 0), r=norm_r, visible=True)
    _, c = b.constraint("PlaneConstraint", "PlaneConstraint_Tilted", a0_r, a1_r, visible=True, color=107)
    _, ramp = b.part("TiltedPlane", (cols_x[0], 5.0, z), (9.0, 0.6, 8.0), color=(70, 125, 120), anchored=True, r=plane_r, children=a0 + c)
    pk_cf = cf_mul(((cols_x[0], 5.0, z), plane_r), ((-2.0, 1.2, 0.0), IDENT_R))
    _, puck = b.part("PlanePuck", pk_cf[0], (2.0, 1.2, 2.0), color=(85, 235, 210), anchored=False, r=pk_cf[1], children=a1)
    station("PlaneConstraint_Tilted", cols_x[0], z, "PlaneConstraint\nTilted Plane", ramp + puck)

    # 18. Legacy Plane on tilted plane
    a0_r, a0 = b.attachment("LegacyPlaneA0", (0, 1.2, 0), r=norm_r, visible=True)
    a1_r, a1 = b.attachment("LegacyPlaneA1", (0, 0, 0), r=norm_r, visible=True)
    _, c = b.constraint("Plane", "LegacyPlane_Tilted", a0_r, a1_r, visible=True, color=23)
    _, ramp = b.part("LegacyTiltedPlane", (cols_x[1], 5.0, z), (9.0, 0.6, 8.0), color=(70, 95, 135), anchored=True, r=plane_r, children=a0 + c)
    pk_cf = cf_mul(((cols_x[1], 5.0, z), plane_r), ((-2.0, 1.2, 0.0), IDENT_R))
    _, puck = b.part("LegacyPlanePuck", pk_cf[0], (2.0, 1.2, 2.0), color=(115, 175, 255), anchored=False, r=pk_cf[1], children=a1)
    station("LegacyPlane_Tilted", cols_x[1], z, "Legacy Plane\nTilted Plane", ramp + puck)

    # 19. RodConstraint: Pendulum (Length=6)
    a0_r, a0 = b.attachment("RodA0", (0, -0.5, 0), visible=True)
    a1_r, a1 = b.attachment("RodA1", (0, 0, 0), visible=True)
    _, c = b.constraint("RodConstraint", "Rod_Pendulum", a0_r, a1_r, visible=True, color=1005, extra_props=[
        p_float("Length", 6.0),
        p_float("Thickness", 0.16),
    ])
    _, p0 = b.part("RodPivot", (cols_x[2], 12.5, z), (2.5, 1.0, 2.5), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("RodBob", (cols_x[2] + 4.8, 8.4, z), (2.0, 2.0, 2.0), color=(255, 165, 65), anchored=False, shape=0, children=a1)
    station("Rod_Pendulum", cols_x[2], z, "RodConstraint\nPendulum Length=6", p0 + p1)

    # 20. RodConstraint: Limits (LimitAngle0=30, LimitAngle1=30)
    a0_r, a0 = b.attachment("RodA0", (0, -0.5, 0), r=rot_z(-90), visible=True)
    a1_r, a1 = b.attachment("RodA1", (0, 0, 0), r=rot_z(90), visible=True)
    _, c = b.constraint("RodConstraint", "Rod_Limits", a0_r, a1_r, visible=True, color=1009, extra_props=[
        p_float("Length", 6.0),
        p_float("Thickness", 0.16),
        p_bool("LimitsEnabled", True),
        p_float("LimitAngle0", 30.0),
        p_float("LimitAngle1", 30.0),
    ])
    _, p0 = b.part("RodPivot", (cols_x[3], 12.5, z), (2.5, 1.0, 2.5), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("RodLimitBob", (cols_x[3] + 2.5, 6.6, z), (2.0, 2.0, 2.0), color=(255, 230, 75), anchored=False, children=a1)
    station("Rod_Limits", cols_x[3], z, "RodConstraint\nLimitAngle0/1 = 30", p0 + p1)

    # 21. RopeConstraint: Swinging pendulum (Length=8, Restitution=0.2)
    a0_r, a0 = b.attachment("RopeA0", (0, -0.5, 0), visible=True)
    a1_r, a1 = b.attachment("RopeA1", (0, 1.0, 0), visible=True)
    _, c = b.constraint("RopeConstraint", "Rope_Pendulum", a0_r, a1_r, visible=True, color=1020, extra_props=[
        p_float("Length", 8.0),
        p_float("Restitution", 0.2),
        p_float("Thickness", 0.16),
    ])
    _, p0 = b.part("RopePivot", (cols_x[4], 14.0, z), (2.5, 1.0, 2.5), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("RopeBob", (cols_x[4] + 5.5, 9.0, z), (2.0, 2.0, 2.0), color=(95, 235, 115), anchored=False, shape=0, children=a1)
    station("Rope_Pendulum", cols_x[4], z, "RopeConstraint\nLength=8 Rest=0.2", p0 + p1)

    # 22. RopeConstraint: Winch (WinchEnabled=true, Length=10, WinchTarget=3, WinchSpeed=4, WinchForce=10000)
    a0_r, a0 = b.attachment("WinchA0", (0, -0.5, 0), visible=True)
    a1_r, a1 = b.attachment("WinchA1", (0, 1.0, 0), visible=True)
    _, c = b.constraint("RopeConstraint", "Rope_Winch", a0_r, a1_r, visible=True, color=1019, extra_props=[
        p_float("Length", 10.0),
        p_float("Thickness", 0.16),
        p_bool("WinchEnabled", True),
        p_float("WinchTarget", 3.0),
        p_float("WinchSpeed", 4.0),
        p_float("WinchForce", 10000.0),
        p_float("WinchResponsiveness", 45.0),
    ])
    _, p0 = b.part("WinchCrane", (cols_x[5], 14.5, z), (3.0, 1.0, 3.0), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("WinchCrate", (cols_x[5], 4.5, z), (2.2, 2.0, 2.2), color=(85, 225, 245), anchored=False, children=a1)
    station("Rope_Winch", cols_x[5], z, "RopeConstraint\nWinch Target=3 Speed=4", p0 + p1)

    # 23. SpringConstraint: Anchored-to-dynamic hanging spring
    a0_r, a0 = b.attachment("SprA0", (0, -0.5, 0), visible=True)
    a1_r, a1 = b.attachment("SprA1", (0, 1.0, 0), visible=True)
    _, c = b.constraint("SpringConstraint", "Spring_Hanging", a0_r, a1_r, visible=True, color=1004, extra_props=[
        p_float("FreeLength", 5.0),
        p_float("Stiffness", 300.0),
        p_float("Damping", 5.0),
        p_float("MaxForce", 100000.0),
        p_float("Coils", 8.0),
        p_float("Radius", 0.5),
        p_float("Thickness", 0.12),
    ])
    _, p0 = b.part("SpringHook", (cols_x[6], 14.0, z), (2.5, 1.0, 2.5), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("SpringWeight", (cols_x[6], 8.5, z), (2.0, 2.0, 2.0), color=(245, 95, 95), anchored=False, children=a1)
    station("Spring_AnchoredHanging", cols_x[6], z, "SpringConstraint\nFree=5 k=300 d=5", p0 + p1)

    # 24. SpringConstraint: Dynamic-to-dynamic pair
    a0_r, a0 = b.attachment("SprDynA0", (1.0, 0, 0), visible=True)
    a1_r, a1 = b.attachment("SprDynA1", (-1.0, 0, 0), visible=True)
    _, c = b.constraint("SpringConstraint", "Spring_DynPair", a0_r, a1_r, visible=True, color=1032, extra_props=[
        p_float("FreeLength", 4.0),
        p_float("Stiffness", 200.0),
        p_float("Damping", 6.0),
        p_float("MaxForce", 100000.0),
        p_float("Coils", 7.0),
        p_float("Radius", 0.45),
        p_float("Thickness", 0.12),
    ])
    pen = b.arena_pen(cols_x[7], z, sx=14.0, sz=8.0, wall_h=1.5)
    _, p0 = b.part("DynBoxA", (cols_x[7] - 4.0, 1.6, z), (2.0, 2.0, 2.0), color=(255, 115, 195), anchored=False, children=a0 + c)
    _, p1 = b.part("DynBoxB", (cols_x[7] + 4.0, 1.6, z), (2.0, 2.0, 2.0), color=(195, 115, 255), anchored=False, children=a1)
    station("Spring_DynamicPair", cols_x[7], z, "SpringConstraint\nDynamic-to-Dynamic", pen + p0 + p1)

    # --- ROW 4: SpringLimits + TorsionSpring + NoCollision (+ Control) + Hidden Controls ---
    z = rows_z[3]

    # 25. SpringConstraint: LimitsEnabled (MinLength=3, MaxLength=7)
    a0_r, a0 = b.attachment("SprLimA0", (0, -0.5, 0), visible=True)
    a1_r, a1 = b.attachment("SprLimA1", (0, 1.0, 0), visible=True)
    _, c = b.constraint("SpringConstraint", "Spring_Limits", a0_r, a1_r, visible=True, color=1006, extra_props=[
        p_float("FreeLength", 5.0),
        p_float("Stiffness", 220.0),
        p_float("Damping", 3.0),
        p_float("MaxForce", 100000.0),
        p_bool("LimitsEnabled", True),
        p_float("MinLength", 3.0),
        p_float("MaxLength", 7.0),
        p_float("Coils", 8.0),
        p_float("Radius", 0.5),
        p_float("Thickness", 0.12),
    ])
    _, p0 = b.part("SpringHook", (cols_x[0], 14.0, z), (2.5, 1.0, 2.5), color=(90, 95, 105), anchored=True, children=a0 + c)
    _, p1 = b.part("HeavyWeight", (cols_x[0], 7.0, z), (2.4, 2.4, 2.4), color=(185, 130, 255), anchored=False, children=a1)
    station("Spring_WithLimits", cols_x[0], z, "SpringConstraint\nLimits [3, 7]", p0 + p1)

    # 26. TorsionSpringConstraint: Oscillating bar (Stiffness=50, Damping=1, LimitsEnabled=true, MaxAngle=60)
    # Pair with a vertical HingeConstraint so the bar oscillates cleanly around Y!
    h0_r, h0 = b.attachment("TorsionA0", (0, 2.0, 0), r=rot_z(90), visible=True)
    h1_r, h1 = b.attachment("TorsionA1", (0, -0.8, 0), r=rot_z(90), visible=True)
    _, guide_h = b.constraint("HingeConstraint", "TorsionGuideHinge", h0_r, h1_r, visible=False, color=194)
    _, ts = b.constraint("TorsionSpringConstraint", "TorsionSpring_Demo", h0_r, h1_r, visible=True, color=1015, extra_props=[
        p_float("Stiffness", 50.0),
        p_float("Damping", 1.0),
        p_float("MaxTorque", 100000.0),
        p_bool("LimitsEnabled", True),
        p_float("MaxAngle", 60.0),
        p_float("Restitution", 0.2),
        p_float("Coils", 6.0),
        p_float("Radius", 0.7),
    ])
    _, p0 = b.part("TorsionBase", (cols_x[1], 2.5, z), (2.5, 4.0, 2.5), color=(90, 95, 105), anchored=True, children=h0 + guide_h + ts)
    _, p1 = b.part("TorsionBar", (cols_x[1], 5.3, z), (7.0, 1.0, 1.2), color=(225, 95, 225), anchored=False, r=rot_y(45), children=h1)
    station("TorsionSpring_Oscillator", cols_x[1], z, "TorsionSpringConstraint\nk=50 d=1 MaxAngle=60", p0 + p1)

    # 27. NoCollisionConstraint (falling green cube passes straight through anchored platform!)
    plat_r, plat_x = b.part("NoCollidePlatform", (cols_x[2], 4.5, z), (6.0, 1.0, 6.0), color=(70, 150, 130), anchored=True, transparency=0.25)
    box_r, box_x = b.part("PassThroughBox", (cols_x[2], 10.5, z), (2.2, 2.2, 2.2), color=(80, 245, 130), anchored=False)
    _, ncc = b.item("NoCollisionConstraint", [
        p_str("Name", "NoCollision_Demo"),
        p_ref("Part0", plat_r),
        p_ref("Part1", box_r),
        p_bool("Enabled", True),
    ])
    station("NoCollision_Active", cols_x[2], z, "NoCollisionConstraint\nBox Falls Through", plat_x + box_x + ncc)

    # 28. Control pair WITHOUT NoCollisionConstraint (orange cube lands on platform)
    _, plat_x = b.part("SolidPlatform", (cols_x[3], 4.5, z), (6.0, 1.0, 6.0), color=(135, 95, 70), anchored=True, transparency=0.25)
    _, box_x = b.part("SolidLandingBox", (cols_x[3], 10.5, z), (2.2, 2.2, 2.2), color=(255, 165, 65), anchored=False)
    station("NoCollision_Control", cols_x[3], z, "Control (No NCC)\nBox Lands on Top", plat_x + box_x)

    # 29. Visible=false Control (Hinge + Spring hidden adornments)
    a0_r, a0 = b.attachment("HidA0", (0, -0.5, 0), visible=False)
    a1_r, a1 = b.attachment("HidA1", (0, 1.0, 0), visible=False)
    _, sp_hid = b.constraint("SpringConstraint", "HiddenSpring", a0_r, a1_r, visible=False, color=1004, extra_props=[
        p_float("FreeLength", 4.5),
        p_float("Stiffness", 280.0),
        p_float("Damping", 6.0),
        p_float("MaxForce", 100000.0),
    ])
    _, p0 = b.part("HiddenTop", (cols_x[4], 13.0, z), (2.5, 1.0, 2.5), color=(100, 105, 115), anchored=True, children=a0 + sp_hid)
    _, p1 = b.part("HiddenBob", (cols_x[4], 8.0, z), (2.0, 2.0, 2.0), color=(150, 155, 165), anchored=False, children=a1)
    station("Control_HiddenSpring", cols_x[4], z, "Visible=false Control\nHidden Spring", p0 + p1)

    # 30. Visible=false Control (Hidden Rope)
    a0_r, a0 = b.attachment("HidRopeA0", (0, -0.5, 0), visible=False)
    a1_r, a1 = b.attachment("HidRopeA1", (0, 1.0, 0), visible=False)
    _, rp_hid = b.constraint("RopeConstraint", "HiddenRope", a0_r, a1_r, visible=False, color=1019, extra_props=[p_float("Length", 7.0)])
    _, p0 = b.part("HiddenRopeTop", (cols_x[5], 13.0, z), (2.5, 1.0, 2.5), color=(100, 105, 115), anchored=True, children=a0 + rp_hid)
    _, p1 = b.part("HiddenRopeBob", (cols_x[5] + 3.5, 8.5, z), (2.0, 2.0, 2.0), color=(150, 155, 165), anchored=False, children=a1)
    station("Control_HiddenRope", cols_x[5], z, "Visible=false Control\nHidden Rope", p0 + p1)

    b.station_counts["04_Mechanical_Constraints"] = stations
    return b.folder("04_Mechanical_Constraints", "".join(items))[1]


# ---------------------------------------------------------------------------
# Bay 5 — Mover Constraints (ALL 7 classes)
# ---------------------------------------------------------------------------
def build_bay5(b: Builder):
    accent = (130, 80, 210)
    cx, cz = 110.0, 50.0
    items = [b.bay_platform("BAY 05: MOVER CONSTRAINTS", "AlignPosition, AlignOrientation, LinearVelocity, AngularVelocity, VectorForce, Torque & LineForce", cx, cz, 196.0, 126.0, accent)]
    stations = 0

    def station(name, x, z, label, content_xml):
        nonlocal stations
        stations += 1
        _, f = b.folder(name, b.placard(label, x, z + 8.0, width=11.0, accent=accent) + content_xml)
        items.append(f)

    rows_z = [8.0, 36.0, 64.0, 92.0]
    cols8 = [26.0 + i * 24.0 for i in range(8)]

    # --- ROW 1 (Z = 8): AlignPosition (5 stations) ---
    z = rows_z[0]

    # 1. AlignPosition: OneAttachment hover
    x = cols8[0]
    a0_r, a0 = b.attachment("AP_A0", visible=True)
    _, ap = b.constraint("AlignPosition", "AP_OneAtt", a0_r, None, visible=True, color=1004, extra_props=[
        p_token("Mode", 0),
        p_vec3("Position", x, 8.5, z),
        p_float("MaxForce", 50000.0),
        p_float("MaxVelocity", 40.0),
        p_float("Responsiveness", 15.0),
    ])
    _, p0 = b.part("HoverBlock", (x, 2.5, z), (2.2, 2.2, 2.2), color=(245, 95, 95), anchored=False, children=a0 + ap)
    _, mark = b.part("TargetMarker", (x, 8.5, z), (0.8, 0.8, 0.8), color=(255, 230, 90), anchored=True, can_collide=False, material=288, transparency=0.4)
    station("AlignPos_OneAttachment", x, z, "AlignPosition\nOneAttachment Hover", p0 + mark)

    # 2. AlignPosition: TwoAttachment chasing moving target
    x = cols8[1]
    a0_r, a0 = b.attachment("AP_A0", visible=True)
    a1_r, a1 = b.attachment("AP_A1", visible=True)
    _, ap = b.constraint("AlignPosition", "AP_TwoAtt", a0_r, a1_r, visible=True, color=1005, extra_props=[
        p_token("Mode", 1),
        p_float("MaxForce", 50000.0),
        p_float("MaxVelocity", 30.0),
        p_float("Responsiveness", 12.0),
    ])
    _, tgt = b.part("AlignPosMovingTarget", (x, 8.0, z), (1.4, 1.4, 1.4), color=(255, 195, 65), anchored=True, can_collide=False, material=288, children=a1)
    _, chaser = b.part("ChaserBlock", (x, 3.0, z), (2.2, 2.2, 2.2), color=(255, 145, 70), anchored=False, can_collide=False, children=a0 + ap)
    station("AlignPos_TwoAttachment", x, z, "AlignPosition\nTwoAtt Chasing Target", tgt + chaser)

    # 3. AlignPosition: RigidityEnabled=true
    x = cols8[2]
    a0_r, a0 = b.attachment("AP_A0", visible=True)
    _, ap = b.constraint("AlignPosition", "AP_Rigid", a0_r, None, visible=True, color=1009, extra_props=[
        p_token("Mode", 0),
        p_vec3("Position", x, 8.5, z),
        p_bool("RigidityEnabled", True),
    ])
    _, p0 = b.part("RigidHoverBlock", (x, 3.0, z), (2.2, 2.2, 2.2), color=(255, 235, 80), anchored=False, children=a0 + ap)
    station("AlignPos_Rigidity", x, z, "AlignPosition\nRigidityEnabled = true", p0)

    # 4. AlignPosition: ForceLimitMode=PerAxis
    x = cols8[3]
    a0_r, a0 = b.attachment("AP_A0", visible=True)
    _, ap = b.constraint("AlignPosition", "AP_PerAxis", a0_r, None, visible=True, color=1020, extra_props=[
        p_token("Mode", 0),
        p_vec3("Position", x, 8.5, z),
        p_token("ForceLimitMode", 1),
        p_token("ForceRelativeTo", 2),
        p_vec3("MaxAxesForce", 4000.0, 50000.0, 4000.0),
        p_float("Responsiveness", 15.0),
    ])
    _, p0 = b.part("PerAxisBlock", (x - 3.0, 2.5, z), (2.2, 2.2, 2.2), color=(95, 235, 120), anchored=False, children=a0 + ap)
    station("AlignPos_PerAxis", x, z, "AlignPosition\nForceLimitMode=PerAxis", p0)

    # 5. AlignPosition: ReactionForceEnabled=true between two dynamic parts
    x = cols8[4]
    a0_r, a0 = b.attachment("AP_A0", visible=True)
    a1_r, a1 = b.attachment("AP_A1", visible=True)
    _, ap = b.constraint("AlignPosition", "AP_Reaction", a0_r, a1_r, visible=True, color=1019, extra_props=[
        p_token("Mode", 1),
        p_bool("ReactionForceEnabled", True),
        p_float("MaxForce", 6000.0),
        p_float("Responsiveness", 8.0),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=10.0, wall_h=1.5)
    _, p0 = b.part("DynA", (x - 4.0, 1.8, z), (2.0, 2.0, 2.0), color=(85, 225, 245), anchored=False, children=a0 + ap)
    _, p1 = b.part("DynB", (x + 4.0, 1.8, z), (2.0, 2.0, 2.0), color=(95, 165, 255), anchored=False, children=a1)
    station("AlignPos_ReactionForce", x, z, "AlignPosition\nReactionForceEnabled", pen + p0 + p1)

    # --- ROW 2 (Z = 36): AlignOrientation (6 stations) ---
    z = rows_z[1]

    def hover_holder(att_ref, x, y, z):
        # Quiet hidden AlignPosition so AlignOrientation test blocks float cleanly in midair
        return b.constraint("AlignPosition", "FloatHolder", att_ref, None, visible=False, color=194, extra_props=[
            p_token("Mode", 0),
            p_vec3("Position", x, y, z),
            p_float("MaxForce", 80000.0),
            p_float("Responsiveness", 40.0),
        ])[1]

    # 6. AlignOrientation: OneAttachment AllAxes
    x = cols8[0]
    a0_r, a0 = b.attachment("AO_A0", visible=True)
    _, ao = b.constraint("AlignOrientation", "AO_OneAtt_AllAxes", a0_r, None, visible=True, color=1010, extra_props=[
        p_token("Mode", 0),
        p_token("AlignType", 5),
        p_cf("CFrame", (0, 0, 0), rot_euler(30, 45, 0)),
        p_float("MaxTorque", 30000.0),
        p_float("Responsiveness", 15.0),
    ])
    _, p0 = b.part("OriBlock", (x, 7.0, z), (3.6, 1.2, 1.8), color=(95, 135, 255), anchored=False, children=a0 + ao + hover_holder(a0_r, x, 7.0, z))
    station("AlignOri_OneAtt_AllAxes", x, z, "AlignOrientation\nOneAtt AllAxes", p0)

    # 7. AlignOrientation: TwoAttachment AllAxes
    x = cols8[1]
    a0_r, a0 = b.attachment("AO_A0", visible=True)
    a1_r, a1 = b.attachment("AO_A1", visible=True)
    _, ao = b.constraint("AlignOrientation", "AO_TwoAtt_AllAxes", a0_r, a1_r, visible=True, color=1006, extra_props=[
        p_token("Mode", 1),
        p_token("AlignType", 5),
        p_float("MaxTorque", 30000.0),
        p_float("Responsiveness", 15.0),
    ])
    _, refp = b.part("OriReference", (x - 4.0, 7.0, z), (2.4, 0.8, 1.2), color=(150, 120, 210), anchored=True, r=rot_euler(-25, 40, 20), children=a1)
    _, p0 = b.part("OriFollower", (x + 1.5, 7.0, z), (3.6, 1.2, 1.8), color=(185, 130, 255), anchored=False, children=a0 + ao + hover_holder(a0_r, x + 1.5, 7.0, z))
    station("AlignOri_TwoAtt_AllAxes", x, z, "AlignOrientation\nTwoAtt AllAxes", refp + p0)

    # 8. AlignOrientation: PrimaryAxisParallel
    x = cols8[2]
    a0_r, a0 = b.attachment("AO_A0", visible=True)
    a1_r, a1 = b.attachment("AO_A1", visible=True)
    _, ao = b.constraint("AlignOrientation", "AO_Parallel", a0_r, a1_r, visible=True, color=1032, extra_props=[
        p_token("Mode", 1),
        p_token("AlignType", 2),
        p_float("MaxTorque", 30000.0),
        p_float("Responsiveness", 15.0),
    ])
    _, refp = b.part("RefParallel", (x - 4.0, 7.0, z), (2.8, 0.8, 0.8), color=(190, 95, 150), anchored=True, r=rot_z(40), children=a1)
    _, p0 = b.part("BlockParallel", (x + 1.5, 7.0, z), (3.8, 1.0, 1.0), color=(255, 110, 195), anchored=False, children=a0 + ao + hover_holder(a0_r, x + 1.5, 7.0, z))
    station("AlignOri_PrimaryAxisParallel", x, z, "AlignOrientation\nPrimaryAxisParallel", refp + p0)

    # 9. AlignOrientation: PrimaryAxisPerpendicular
    x = cols8[3]
    a0_r, a0 = b.attachment("AO_A0", visible=True)
    a1_r, a1 = b.attachment("AO_A1", visible=True)
    _, ao = b.constraint("AlignOrientation", "AO_Perp", a0_r, a1_r, visible=True, color=1015, extra_props=[
        p_token("Mode", 1),
        p_token("AlignType", 3),
        p_float("MaxTorque", 30000.0),
        p_float("Responsiveness", 15.0),
    ])
    _, refp = b.part("RefPerp", (x - 4.0, 7.0, z), (2.8, 0.8, 0.8), color=(155, 80, 175), anchored=True, r=rot_z(15), children=a1)
    _, p0 = b.part("BlockPerp", (x + 1.5, 7.0, z), (3.8, 1.0, 1.0), color=(215, 95, 235), anchored=False, children=a0 + ao + hover_holder(a0_r, x + 1.5, 7.0, z))
    station("AlignOri_PrimaryAxisPerp", x, z, "AlignOrientation\nPrimaryAxisPerpendicular", refp + p0)

    # 10. AlignOrientation: PrimaryAxisLookAt (pointing at off-axis LookAtPosition!)
    x = cols8[4]
    look_pos = (x + 5.5, 11.0, z - 4.5)
    a0_r, a0 = b.attachment("AO_LookAtA0", visible=True)
    _, ao = b.constraint("AlignOrientation", "AO_LookAt", a0_r, None, visible=True, color=1009, extra_props=[
        p_token("Mode", 0),
        p_token("AlignType", 4),
        p_vec3("LookAtPosition", *look_pos),
        p_float("MaxTorque", 30000.0),
        p_float("Responsiveness", 18.0),
    ])
    _, beacon = b.part("LookAtBeacon", look_pos, (1.4, 1.4, 1.4), color=(255, 240, 60), anchored=True, can_collide=False, shape=0, material=288)
    _, p0 = b.part("LookAtPointer", (x, 7.0, z), (4.2, 1.0, 1.0), color=(255, 210, 70), anchored=False, children=a0 + ao + hover_holder(a0_r, x, 7.0, z))
    station("AlignOri_PrimaryAxisLookAt", x, z, "AlignOrientation\nPrimaryAxisLookAt", beacon + p0)

    # 11. AlignOrientation: RigidityEnabled=true
    x = cols8[5]
    a0_r, a0 = b.attachment("AO_RigidA0", visible=True)
    _, ao = b.constraint("AlignOrientation", "AO_Rigid", a0_r, None, visible=True, color=1020, extra_props=[
        p_token("Mode", 0),
        p_token("AlignType", 5),
        p_cf("CFrame", (0, 0, 0), rot_euler(0, 45, 35)),
        p_bool("RigidityEnabled", True),
    ])
    _, p0 = b.part("RigidOriBlock", (x, 7.0, z), (3.6, 1.2, 1.8), color=(95, 235, 125), anchored=False, children=a0 + ao + hover_holder(a0_r, x, 7.0, z))
    station("AlignOri_Rigidity", x, z, "AlignOrientation\nRigidityEnabled = true", p0)

    # --- ROW 3 (Z = 64): LinearVelocity (5 stations) ---
    z = rows_z[2]

    # 12. LinearVelocity: Line (RelativeTo=World)
    x = cols8[0]
    a0_r, a0 = b.attachment("LV_A0", visible=True)
    _, lv = b.constraint("LinearVelocity", "LV_LineWorld", a0_r, None, visible=True, color=1004, extra_props=[
        p_token("VelocityConstraintMode", 0),
        p_token("RelativeTo", 2),
        p_vec3("LineDirection", 1.0, 0.0, 0.0),
        p_float("LineVelocity", 4.0),
        p_float("MaxForce", 10000.0),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=10.0)
    _, p0 = b.part("LV_Block", (x - 4.0, 1.6, z), (2.0, 2.0, 2.0), color=(245, 95, 95), anchored=False, children=a0 + lv)
    station("LinVel_LineWorld", x, z, "LinearVelocity\nLine (World)", pen + p0)

    # 13. LinearVelocity: Line (RelativeTo=Attachment0 on rotated part!)
    x = cols8[1]
    a0_r, a0 = b.attachment("LV_A0", visible=True)
    _, lv = b.constraint("LinearVelocity", "LV_LineAtt0", a0_r, None, visible=True, color=1005, extra_props=[
        p_token("VelocityConstraintMode", 0),
        p_token("RelativeTo", 0),
        p_float("LineVelocity", 4.0),
        p_float("MaxForce", 10000.0),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=12.0)
    _, p0 = b.part("LV_RotatedBlock", (x - 3.0, 1.6, z + 2.0), (2.6, 1.8, 1.8), color=(255, 165, 65), anchored=False, r=rot_y(45), children=a0 + lv)
    station("LinVel_LineAtt0Rotated", x, z, "LinearVelocity\nLine (Att0 Rotated 45)", pen + p0)

    # 14. LinearVelocity: Plane
    x = cols8[2]
    a0_r, a0 = b.attachment("LV_A0", visible=True)
    _, lv = b.constraint("LinearVelocity", "LV_Plane", a0_r, None, visible=True, color=1009, extra_props=[
        p_token("VelocityConstraintMode", 1),
        p_token("RelativeTo", 2),
        p_vec3("PrimaryTangentAxis", 1.0, 0.0, 0.0),
        p_vec3("SecondaryTangentAxis", 0.0, 0.0, 1.0),
        p_vec2("PlaneVelocity", 3.0, -2.0),
        p_float("MaxForce", 10000.0),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=12.0)
    _, p0 = b.part("LV_PlaneBlock", (x - 3.0, 1.6, z + 2.0), (2.2, 1.8, 2.2), color=(255, 235, 80), anchored=False, children=a0 + lv)
    station("LinVel_Plane", x, z, "LinearVelocity\nPlane Mode", pen + p0)

    # 15. LinearVelocity: Vector (PerAxis force limit)
    x = cols8[3]
    a0_r, a0 = b.attachment("LV_A0", visible=True)
    _, lv = b.constraint("LinearVelocity", "LV_VectorPerAxis", a0_r, None, visible=True, color=1020, extra_props=[
        p_token("VelocityConstraintMode", 2),
        p_token("RelativeTo", 2),
        p_token("ForceLimitMode", 1),
        p_vec3("MaxAxesForce", 8000.0, 30000.0, 8000.0),
        p_vec3("VectorVelocity", 2.5, 0.0, -2.0),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=12.0)
    _, p0 = b.part("LV_VecBlock", (x - 3.0, 2.5, z + 2.0), (2.0, 2.0, 2.0), color=(95, 235, 120), anchored=False, children=a0 + lv)
    station("LinVel_VectorPerAxis", x, z, "LinearVelocity\nVector (PerAxis)", pen + p0)

    # 16. LinearVelocity: ReactionForceEnabled=true
    x = cols8[4]
    a0_r, a0 = b.attachment("LV_A0", visible=True)
    a1_r, a1 = b.attachment("LV_A1", visible=True)
    _, lv = b.constraint("LinearVelocity", "LV_Reaction", a0_r, a1_r, visible=True, color=1019, extra_props=[
        p_token("VelocityConstraintMode", 2),
        p_token("RelativeTo", 1),
        p_bool("ReactionForceEnabled", True),
        p_vec3("VectorVelocity", 3.0, 0.0, 0.0),
        p_float("MaxForce", 5000.0),
    ])
    pen = b.arena_pen(x, z, sx=16.0, sz=10.0)
    _, p0 = b.part("LV_ReactA", (x - 3.0, 1.6, z), (2.0, 2.0, 2.0), color=(85, 225, 245), anchored=False, children=a0 + lv)
    _, p1 = b.part("LV_ReactB", (x + 3.0, 1.6, z), (2.0, 2.0, 2.0), color=(95, 165, 255), anchored=False, children=a1)
    station("LinVel_ReactionForce", x, z, "LinearVelocity\nReactionForceEnabled", pen + p0 + p1)

    # --- ROW 4 (Z = 92): AngularVelocity (3) + VectorForce (2) + Torque (1) + LineForce (2) ---
    z = rows_z[3]

    # 17. AngularVelocity: RelativeTo=World
    x = cols8[0]
    a0_r, a0 = b.attachment("AV_A0", visible=True)
    _, av = b.constraint("AngularVelocity", "AV_World", a0_r, None, visible=True, color=1010, extra_props=[
        p_vec3("AngularVelocity", 0.0, 4.0, 0.0),
        p_float("MaxTorque", 5000.0),
        p_token("RelativeTo", 2),
    ])
    _, p0 = b.part("SpinWorld", (x, 1.8, z), (3.8, 1.8, 1.4), color=(95, 135, 255), anchored=False, children=a0 + av)
    station("AngVel_World", x, z, "AngularVelocity\nRelativeTo = World", p0)

    # 18. AngularVelocity: RelativeTo=Attachment0
    x = cols8[1]
    a0_r, a0 = b.attachment("AV_A0", r=rot_z(30), visible=True)
    _, av = b.constraint("AngularVelocity", "AV_Att0", a0_r, None, visible=True, color=1006, extra_props=[
        p_vec3("AngularVelocity", 4.5, 0.0, 0.0),
        p_float("MaxTorque", 5000.0),
        p_token("RelativeTo", 0),
    ])
    _, p0 = b.part("SpinAtt0", (x, 5.5, z), (3.8, 1.4, 1.4), color=(185, 130, 255), anchored=False, children=a0 + av + hover_holder(a0_r, x, 5.5, z))
    station("AngVel_Att0", x, z, "AngularVelocity\nRelativeTo = Att0", p0)

    # 19. AngularVelocity: ReactionTorqueEnabled=true
    x = cols8[2]
    a0_r, a0 = b.attachment("AV_ReactA0", visible=True)
    a1_r, a1 = b.attachment("AV_ReactA1", visible=True)
    _, av = b.constraint("AngularVelocity", "AV_Reaction", a0_r, a1_r, visible=True, color=1032, extra_props=[
        p_vec3("AngularVelocity", 0.0, 4.0, 0.0),
        p_float("MaxTorque", 4000.0),
        p_token("RelativeTo", 1),
        p_bool("ReactionTorqueEnabled", True),
    ])
    _, p0 = b.part("SpinDiskTop", (x, 7.0, z), (4.0, 1.0, 1.4), color=(255, 110, 195), anchored=False, children=a0 + av + hover_holder(a0_r, x, 7.0, z))
    _, p1 = b.part("SpinDiskBot", (x, 4.0, z), (4.0, 1.0, 1.4), color=(175, 95, 225), anchored=False, children=a1 + hover_holder(a1_r, x, 4.0, z))
    station("AngVel_ReactionTorque", x, z, "AngularVelocity\nReactionTorqueEnabled", p0 + p1)

    # 20. VectorForce: Counter-gravity hover (RelativeTo=World)
    # 2x2x2 Plastic (density 0.7): mass = 5.6, weight = 5.6 * 196.2 = 1098.72
    x = cols8[3]
    a0_r, a0 = b.attachment("VF_A0", visible=True)
    _, vf = b.constraint("VectorForce", "VF_Hover", a0_r, None, visible=True, color=1020, extra_props=[
        p_vec3("Force", 0.0, 1098.72, 0.0),
        p_token("RelativeTo", 2),
        p_bool("ApplyAtCenterOfMass", True),
    ])
    _, p0 = b.part("HoverCube", (x, 5.5, z), (2.0, 2.0, 2.0), color=(95, 235, 125), anchored=False, material=256, children=a0 + vf)
    station("VecForce_HoverWorld", x, z, "VectorForce\nCounter-Gravity Hover", p0)

    # 21. VectorForce: Local thrust (RelativeTo=Attachment0, ApplyAtCenterOfMass=false)
    x = cols8[4]
    a0_r, a0 = b.attachment("VF_A0", (0, 0, 1.0), visible=True)
    _, vf = b.constraint("VectorForce", "VF_LocalOffCOM", a0_r, None, visible=True, color=1005, extra_props=[
        p_vec3("Force", 160.0, 0.0, 0.0),
        p_token("RelativeTo", 0),
        p_bool("ApplyAtCenterOfMass", False),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=12.0)
    _, p0 = b.part("ThrustCube", (x - 2.0, 1.6, z), (2.2, 2.0, 2.6), color=(255, 165, 65), anchored=False, children=a0 + vf)
    station("VecForce_LocalOffCOM", x, z, "VectorForce\nAtt0 ApplyAtCOM=false", pen + p0)

    # 22. Torque: Spinning block (RelativeTo=Attachment0)
    x = cols8[5]
    a0_r, a0 = b.attachment("TQ_A0", visible=True)
    _, tq = b.constraint("Torque", "Torque_LocalSpin", a0_r, None, visible=True, color=1015, extra_props=[
        p_vec3("Torque", 0.0, 350.0, 0.0),
        p_token("RelativeTo", 0),
    ])
    _, p0 = b.part("TorqueBlock", (x, 1.8, z), (4.0, 1.8, 1.4), color=(220, 95, 230), anchored=False, children=a0 + tq)
    station("Torque_SpinLocal", x, z, "Torque\nRelativeTo = Att0", p0)

    # 23. LineForce: Two dynamic spheres attracting (Magnitude=50, ReactionForceEnabled=true)
    x = cols8[6]
    a0_r, a0 = b.attachment("LF_A0", visible=True)
    a1_r, a1 = b.attachment("LF_A1", visible=True)
    _, lf = b.constraint("LineForce", "LF_Attract", a0_r, a1_r, visible=True, color=1019, extra_props=[
        p_float("Magnitude", 50.0),
        p_float("MaxForce", 1000.0),
        p_bool("InverseSquareLaw", False),
        p_bool("ApplyAtCenterOfMass", True),
        p_bool("ReactionForceEnabled", True),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=10.0)
    _, s0 = b.part("AttractSphereA", (x - 4.0, 1.8, z), (2.2, 2.2, 2.2), color=(85, 225, 245), anchored=False, shape=0, children=a0 + lf)
    _, s1 = b.part("AttractSphereB", (x + 4.0, 1.8, z), (2.2, 2.2, 2.2), color=(95, 155, 255), anchored=False, shape=0, children=a1)
    station("LineForce_Attract", x, z, "LineForce\nAttract (Mag=50)", pen + s0 + s1)

    # 24. LineForce: Repelling with InverseSquareLaw=true
    x = cols8[7]
    a0_r, a0 = b.attachment("LF_A0", visible=True)
    a1_r, a1 = b.attachment("LF_A1", visible=True)
    _, lf = b.constraint("LineForce", "LF_RepelInvSq", a0_r, a1_r, visible=True, color=1004, extra_props=[
        p_float("Magnitude", -800.0),
        p_float("MaxForce", 2000.0),
        p_bool("InverseSquareLaw", True),
        p_bool("ApplyAtCenterOfMass", True),
        p_bool("ReactionForceEnabled", True),
    ])
    pen = b.arena_pen(x, z, sx=14.0, sz=10.0)
    _, s0 = b.part("RepelSphereA", (x - 2.0, 1.8, z), (2.2, 2.2, 2.2), color=(245, 95, 95), anchored=False, shape=0, children=a0 + lf)
    _, s1 = b.part("RepelSphereB", (x + 2.0, 1.8, z), (2.2, 2.2, 2.2), color=(255, 175, 75), anchored=False, shape=0, children=a1)
    station("LineForce_RepelInvSq", x, z, "LineForce\nRepel (InverseSquare)", pen + s0 + s1)

    b.station_counts["05_Mover_Constraints"] = stations
    return b.folder("05_Mover_Constraints", "".join(items))[1]


# ---------------------------------------------------------------------------
# Bay 6 — Legacy BodyMovers (ALL 7 concrete classes)
# ---------------------------------------------------------------------------
def build_bay6(b: Builder):
    accent = (210, 115, 45)
    cx, cz = -110.0, 165.0
    items = [b.bay_platform("BAY 06: LEGACY BODY MOVERS", "BodyForce, BodyThrust, BodyVelocity, BodyAngularVelocity, BodyGyro, BodyPosition & RocketPropulsion", cx, cz, 166.0, 62.0, accent)]
    stations = 0

    def station(name, x, z, label, content_xml):
        nonlocal stations
        stations += 1
        _, f = b.folder(name, b.placard(label, x, z + 14.0, width=12.0, accent=accent) + content_xml)
        items.append(f)

    xs = [-176.0 + i * 22.0 for i in range(7)]
    z = 166.0

    # 1. BodyForce (hovering 2x2x2 Plastic block, weight = 1098.72)
    _, bf = b.item("BodyForce", [p_str("Name", "HoverBodyForce"), p_vec3("Force", 0.0, 1098.72, 0.0)])
    _, p0 = b.part("BF_HoverBlock", (xs[0], 5.5, z), (2.0, 2.0, 2.0), color=(245, 160, 75), anchored=False, material=256, children=bf)
    station("Legacy_BodyForce", xs[0], z, "BodyForce\nCounter-Gravity Hover", p0)

    # 2. BodyThrust (offset Location spinning + pushing block)
    _, bt = b.item("BodyThrust", [
        p_str("Name", "SpinBodyThrust"),
        p_vec3("Force", 180.0, 0.0, 0.0),
        p_vec3("Location", 0.0, 0.0, 1.2),
    ])
    pen = b.arena_pen(xs[1], z, sx=15.0, sz=15.0)
    _, p0 = b.part("BT_ThrustBlock", (xs[1] - 2.0, 1.8, z), (2.4, 2.0, 2.8), color=(240, 125, 65), anchored=False, children=bt)
    station("Legacy_BodyThrust", xs[1], z, "BodyThrust\nOffset Location Push+Spin", pen + p0)

    # 3. BodyVelocity (gliding block at target velocity)
    _, bv = b.item("BodyVelocity", [
        p_str("Name", "GlideBodyVelocity"),
        p_vec3("Velocity", 0.0, 0.0, -4.0),
        p_vec3("MaxForce", 4000.0, 4000.0, 4000.0),
        p_float("P", 1250.0),
    ])
    pen = b.arena_pen(xs[2], z, sx=12.0, sz=22.0)
    _, p0 = b.part("BV_GlideBlock", (xs[2], 2.0, z + 7.0), (2.4, 2.0, 2.4), color=(255, 200, 70), anchored=False, children=bv)
    station("Legacy_BodyVelocity", xs[2], z, "BodyVelocity\nGlide Vel=(0,0,-4)", pen + p0)

    # 4. BodyAngularVelocity (spinning block)
    _, bav = b.item("BodyAngularVelocity", [
        p_str("Name", "SpinBodyAngVel"),
        p_vec3("AngularVelocity", 0.0, 5.0, 0.0),
        p_vec3("MaxTorque", 4000.0, 4000.0, 4000.0),
        p_float("P", 1250.0),
    ])
    _, p0 = b.part("BAV_SpinBlock", (xs[3], 1.8, z), (4.4, 1.8, 1.4), color=(235, 110, 110), anchored=False, children=bav)
    station("Legacy_BodyAngularVelocity", xs[3], z, "BodyAngularVelocity\nSpin AngVel=(0,5,0)", p0)

    # 5. BodyGyro (tilted orientation hold + gentle hover BodyForce so it floats while holding angle)
    _, bg = b.item("BodyGyro", [
        p_str("Name", "HoldBodyGyro"),
        p_cf("CFrame", (0, 0, 0), rot_euler(30, 35, 20)),
        p_vec3("MaxTorque", 400000.0, 400000.0, 400000.0),
        p_float("P", 3000.0),
        p_float("D", 500.0),
    ])
    _, bgh = b.item("BodyPosition", [
        p_str("Name", "GyroFloatPos"),
        p_vec3("Position", xs[4], 6.5, z),
        p_vec3("MaxForce", 20000.0, 20000.0, 20000.0),
        p_float("P", 10000.0),
        p_float("D", 1250.0),
    ])
    _, p0 = b.part("BG_TiltBlock", (xs[4], 6.5, z), (3.8, 1.4, 2.0), color=(190, 125, 245), anchored=False, children=bg + bgh)
    station("Legacy_BodyGyro", xs[4], z, "BodyGyro\nTilted Orientation Hold", p0)

    # 6. BodyPosition (floating up to target Position)
    _, bp = b.item("BodyPosition", [
        p_str("Name", "FloatBodyPosition"),
        p_vec3("Position", xs[5], 9.5, z),
        p_vec3("MaxForce", 20000.0, 20000.0, 20000.0),
        p_float("P", 10000.0),
        p_float("D", 1250.0),
    ])
    _, p0 = b.part("BP_FloatBlock", (xs[5], 2.0, z), (2.4, 2.4, 2.4), color=(105, 225, 165), anchored=False, children=bp)
    _, mark = b.part("BP_TargetMarker", (xs[5], 9.5, z), (0.8, 0.8, 0.8), color=(255, 230, 80), anchored=True, can_collide=False, material=288, transparency=0.4)
    station("Legacy_BodyPosition", xs[5], z, "BodyPosition\nFloat to Y=9.5", p0 + mark)

    # 7. RocketPropulsion (homing missile targeting RocketBeacon; fired by LabController!)
    beacon_ref, beacon_xml = b.part("RocketBeacon", (xs[6], 9.0, z - 14.0), (2.0, 2.0, 2.0), color=(255, 70, 70), anchored=True, can_collide=False, shape=0, material=288)
    _, rp = b.item("RocketPropulsion", [
        p_str("Name", "HomingRocket"),
        p_ref("Target", beacon_ref),
        p_vec3("TargetOffset", 0.0, 0.0, 0.0),
        p_float("TargetRadius", 3.0),
        p_float("MaxSpeed", 25.0),
        p_float("MaxThrust", 4000.0),
        p_vec3("MaxTorque", 400000.0, 400000.0, 0.0),
        p_float("ThrustP", 5.0),
        p_float("ThrustD", 0.001),
        p_float("TurnP", 3000.0),
        p_float("TurnD", 500.0),
        p_float("CartoonFactor", 0.7),
    ])
    _, pad = b.part("LaunchRail", (xs[6], 2.0, z + 10.0), (2.5, 3.0, 4.0), color=(80, 85, 95), anchored=True)
    _, missile = b.part("RocketMissile", (xs[6], 4.5, z + 10.0), (1.2, 1.2, 4.2), color=(255, 225, 85), anchored=False, children=rp)
    station("Legacy_RocketPropulsion", xs[6], z, "RocketPropulsion\nHoming (:Fire() on Play)", beacon_xml + pad + missile)

    b.station_counts["06_Legacy_BodyMovers"] = stations
    return b.folder("06_Legacy_BodyMovers", "".join(items))[1]


# ---------------------------------------------------------------------------
# Bay 7 — Visual & Character Showcase (ConstraintWall gallery)
# ---------------------------------------------------------------------------
def build_bay7(b: Builder):
    accent = (40, 175, 185)
    cx, cz = 100.0, 165.0
    items = [b.bay_platform("BAY 07: CONSTRAINT GALLERY WALL", "Side-by-Side Visible=true Adornment Showcase of Every Concrete Constraint Class", cx, cz, 176.0, 62.0, accent)]

    # Big dark showcase backdrop wall at Z = 148 facing +Z
    wall_z = 148.0
    _, backdrop = b.part("ConstraintWallBackdrop", (cx, 12.5, wall_z - 1.5), (166.0, 24.0, 1.2), color=(30, 34, 44), anchored=True)
    wall_items = [backdrop]

    # Define ALL 21 showcase slots (11 on top row Y=18.5, 10 on bottom row Y=8.5)
    top_specs = [
        ("HingeConstraint", 1004, [p_token("ActuatorType", 2), p_bool("LimitsEnabled", True), p_float("LowerAngle", -45), p_float("UpperAngle", 60), p_float("TargetAngle", 30)]),
        ("BallSocketConstraint", 1005, [p_bool("LimitsEnabled", True), p_float("UpperAngle", 40), p_bool("TwistLimitsEnabled", True), p_float("TwistLowerAngle", -30), p_float("TwistUpperAngle", 30)]),
        ("PrismaticConstraint", 1009, [p_bool("LimitsEnabled", True), p_float("LowerLimit", -2.5), p_float("UpperLimit", 2.5)]),
        ("CylindricalConstraint", 1020, [p_bool("LimitsEnabled", True), p_float("LowerLimit", -2.5), p_float("UpperLimit", 2.5), p_bool("AngularLimitsEnabled", True), p_float("LowerAngle", -45), p_float("UpperAngle", 45), p_float("InclinationAngle", 25), p_bool("RotationAxisVisible", True)]),
        ("UniversalConstraint", 1019, [p_bool("LimitsEnabled", True), p_float("MaxAngle", 45)]),
        ("PlaneConstraint", 1010, []),
        ("Plane", 23, []),
        ("RodConstraint", 1006, [p_float("Length", 5.0), p_float("Thickness", 0.18), p_bool("LimitsEnabled", True), p_float("LimitAngle0", 30), p_float("LimitAngle1", 30)]),
        ("RopeConstraint", 1032, [p_float("Length", 8.5), p_float("Thickness", 0.18)]),
        ("SpringConstraint", 1015, [p_float("FreeLength", 5.0), p_float("Stiffness", 200), p_float("Coils", 8), p_float("Radius", 0.55), p_float("Thickness", 0.14)]),
        ("TorsionSpringConstraint", 107, [p_float("Stiffness", 50), p_bool("LimitsEnabled", True), p_float("MaxAngle", 60), p_float("Coils", 6), p_float("Radius", 0.65)]),
    ]
    bot_specs = [
        ("RigidConstraint", 1001, []),
        ("AnimationConstraint", 1020, [p_bool("IsKinematic", True)]),
        ("NoCollisionConstraint", 1004, None),  # special Part0/Part1
        ("AlignPosition", 1005, [p_token("Mode", 1)]),
        ("AlignOrientation", 1009, [p_token("Mode", 1), p_token("AlignType", 5)]),
        ("LinearVelocity", 1019, [p_token("VelocityConstraintMode", 2), p_vec3("VectorVelocity", 5, 0, 0)]),
        ("AngularVelocity", 1010, [p_vec3("AngularVelocity", 0, 4, 0)]),
        ("VectorForce", 1006, [p_vec3("Force", 0, 500, 0)]),
        ("Torque", 1032, [p_vec3("Torque", 0, 400, 0)]),
        ("LineForce", 1015, [p_float("Magnitude", 60)]),
    ]

    stations = 0

    def add_wall_slot(cls, color_id, extra, sx, sy):
        nonlocal stations
        stations += 1
        lbl = b.sign_board(
            f"Label_{cls}",
            (sx, sy - 3.6, wall_z - 0.5),
            (12.0, 1.5, 0.25),
            cls,
            accent=accent,
            double_sided=False,
            canvas=(560, 80),
        )
        if cls == "NoCollisionConstraint":
            r0, x0 = b.part("PegA", (sx - 1.2, sy, wall_z + 1.0), (2.4, 2.4, 1.4), color=(80, 210, 150), anchored=True, transparency=0.35)
            r1, x1 = b.part("PegB", (sx + 1.2, sy, wall_z + 1.0), (2.4, 2.4, 1.4), color=(240, 110, 110), anchored=True, transparency=0.35)
            _, c = b.item("NoCollisionConstraint", [p_str("Name", cls), p_ref("Part0", r0), p_ref("Part1", r1), p_bool("Enabled", True)])
            _, slot_f = b.folder(f"Wall_{cls}", lbl + x0 + x1 + c)
        else:
            one_att = cls in ("VectorForce", "Torque", "LinearVelocity", "AngularVelocity")
            a0_r, a0 = b.attachment("WallA0", (0.7, 0, 0), visible=True)
            a1_r, a1 = b.attachment("WallA1", (-0.7, 0, 0), visible=True)
            _, c = b.constraint(cls, f"Wall_{cls}", a0_r, None if one_att else a1_r, visible=True, color=color_id, extra_props=extra)
            _, x0 = b.part("Peg0", (sx - 3.2, sy, wall_z + 1.0), (1.4, 1.4, 1.4), color=(115, 130, 155), anchored=True, children=a0 + c)
            _, x1 = b.part("Peg1", (sx + 3.2, sy, wall_z + 1.0), (1.4, 1.4, 1.4), color=(155, 130, 175), anchored=True, children=a1)
            _, slot_f = b.folder(f"Wall_{cls}", lbl + x0 + x1)
        wall_items.append(slot_f)

    for i, (cls, col, extra) in enumerate(top_specs):
        add_wall_slot(cls, col, extra, cx - 72.5 + i * 14.5, 18.5)
    for i, (cls, col, extra) in enumerate(bot_specs):
        add_wall_slot(cls, col, extra, cx - 65.25 + i * 14.5, 8.5)

    _, wall_folder = b.folder("ConstraintWall", "".join(wall_items))
    items.append(wall_folder)

    # Dedicated camera marker in front of the gallery wall
    _, cam_pad = b.part("GalleryViewpointMarker", (cx, 0.75, 188.0), (6.0, 0.5, 4.0), color=accent, anchored=True, material=288)
    cam_lbl = b.placard("Stand Here to View Full ConstraintWall (21 Classes)", cx, 191.5, y=1.8, width=18.0, height=2.2, accent=accent)
    items.append(cam_pad + cam_lbl)

    b.station_counts["07_Visual_And_Character_Showcase"] = stations
    return b.folder("07_Visual_And_Character_Showcase", "".join(items))[1]


# ---------------------------------------------------------------------------
# ServerScriptService/LabController
# ---------------------------------------------------------------------------
LAB_CONTROLLER_SRC = """-- LabController: drives animated showcase demos and prints one startup summary.
local RunService = game:GetService("RunService")

local BAY_NAMES = {
	"01_Attachments_And_Bones",
	"02_Rigid_Joints_And_Welds",
	"03_Motors_Anim_And_SurfaceJoints",
	"04_Mechanical_Constraints",
	"05_Mover_Constraints",
	"06_Legacy_BodyMovers",
	"07_Visual_And_Character_Showcase",
}

local totalInstances = 0
local summaryParts = {}
for _, bayName in ipairs(BAY_NAMES) do
	local bay = workspace:FindFirstChild(bayName)
	if bay then
		local count = #bay:GetDescendants()
		totalInstances += count
		table.insert(summaryParts, string.format("%s=%d", bayName, count))
	end
end
print("[JointsConstraintsLab] Loaded 7 bays (" .. tostring(totalInstances) .. " descendants): " .. table.concat(summaryParts, ", "))

-- Locate animated targets
local trailMover = workspace:FindFirstChild("TrailMover", true)
local trailOrigin = trailMover and trailMover.CFrame or nil

local animMotor6D = workspace:FindFirstChild("AnimatedMotor6D", true)
local animConstraint = workspace:FindFirstChild("KinematicAnimConstraint", true)

local movingTarget = workspace:FindFirstChild("AlignPosMovingTarget", true)
local movingOrigin = movingTarget and movingTarget.CFrame or nil

-- Fire RocketPropulsion after a short startup delay
task.delay(0.5, function()
	local rocket = workspace:FindFirstChild("HomingRocket", true)
	if rocket and rocket:IsA("RocketPropulsion") then
		pcall(function()
			rocket:Fire()
		end)
	end
end)

local t0 = os.clock()
RunService.Stepped:Connect(function()
	local t = os.clock() - t0
	if trailMover and trailOrigin then
		trailMover.CFrame = trailOrigin * CFrame.new(math.sin(t * 2.4) * 3.0, math.cos(t * 1.6) * 1.0, 0)
	end
	if animMotor6D and animMotor6D:IsA("Motor6D") then
		pcall(function()
			animMotor6D.Transform = CFrame.Angles(0, 0, math.sin(t * 2.0) * 1.1)
		end)
	end
	if animConstraint and animConstraint:IsA("AnimationConstraint") then
		pcall(function()
			animConstraint.Transform = CFrame.Angles(0, math.sin(t * 2.2) * 1.0, 0)
		end)
	end
	if movingTarget and movingOrigin then
		movingTarget.CFrame = movingOrigin * CFrame.new(math.sin(t * 1.8) * 3.5, math.cos(t * 1.8) * 1.5, 0)
	end
end)
"""


# ---------------------------------------------------------------------------
# Assemble full place XML
# ---------------------------------------------------------------------------
def build_place():
    b = Builder()

    # Camera looking cleanly from south of spawn across the central hub
    cam_cf = cf_look_at((0.0, 32.0, 52.0), (0.0, 6.0, -45.0))
    cam_ref, cam_xml = b.item(
        "Camera",
        [
            p_str("Name", "Camera"),
            p_cf("CFrame", cam_cf[0], cam_cf[1]),
            p_cf("Focus", (0.0, 6.0, -45.0), IDENT_R),
            p_float("FieldOfView", 70.0),
            p_token("CameraType", 0),
        ],
    )

    _, terrain_xml = b.item("Terrain", [p_str("Name", "Terrain")])

    # 600 x 2 x 600 Baseplate at Y = -1 (top at Y = 0)
    _, baseplate_xml = b.part(
        "Baseplate",
        (0.0, -1.0, 0.0),
        (600.0, 2.0, 600.0),
        color=(58, 63, 74),
        anchored=True,
        locked=True,
        material=272,
    )

    # SpawnLocation at (0, 1, 0) (size 10 x 2 x 10 so bottom rests flush on Y = 0)
    _, spawn_xml = b.part(
        "SpawnLocation",
        (0.0, 1.0, 0.0),
        (10.0, 2.0, 10.0),
        color=(52, 132, 148),
        anchored=True,
        cls="SpawnLocation",
        extra_props=[p_int("Duration", 0), p_bool("AllowTeamChangeOnTouch", False)],
    )

    # Central directory sign near spawn
    overview_text = (
        "JOINTS & CONSTRAINTS LAB (7 BAYS)\n"
        "North: 01 Attachments/Bones (W) | 02 Rigid Joints/Welds (C) | 03 Motors/Anim/Surfaces (E)\n"
        "Mid: 04 Mechanical Constraints (W) | 05 Mover Constraints (E)  --  South: 06 Legacy BodyMovers (W) | 07 ConstraintWall (E)"
    )
    overview_sign = b.sign_board(
        "LabDirectorySign",
        (0.0, 6.5, -16.0),
        (36.0, 6.0, 0.6),
        overview_text,
        accent=(52, 132, 148),
        double_sided=True,
        canvas=(1200, 220),
    )

    bays_xml = "".join([
        build_bay1(b),
        build_bay2(b),
        build_bay3(b),
        build_bay4(b),
        build_bay5(b),
        build_bay6(b),
        build_bay7(b),
    ])

    _, workspace_xml = b.item(
        "Workspace",
        [
            p_str("Name", "Workspace"),
            p_float("Gravity", 196.2),
            p_ref("CurrentCamera", cam_ref),
        ],
        cam_xml + terrain_xml + baseplate_xml + spawn_xml + overview_sign + bays_xml,
    )

    _, lighting_xml = b.item(
        "Lighting",
        [
            p_str("Name", "Lighting"),
            p_float("ClockTime", 14.0),
            p_float("Brightness", 2.0),
            p_bool("GlobalShadows", True),
            p_token("Technology", 4),
        ],
    )

    _, ctrl_script = b.item(
        "Script",
        [
            p_str("Name", "LabController"),
            p_bool("Disabled", False),
            p_protected("Source", LAB_CONTROLLER_SRC),
        ],
    )
    _, sss_xml = b.item("ServerScriptService", [p_str("Name", "ServerScriptService")], ctrl_script)

    _, sp_scripts = b.item("StarterPlayerScripts", [p_str("Name", "StarterPlayerScripts")])
    _, sc_scripts = b.item("StarterCharacterScripts", [p_str("Name", "StarterCharacterScripts")])
    _, starter_player_xml = b.item("StarterPlayer", [p_str("Name", "StarterPlayer")], sp_scripts + sc_scripts)

    simple_services = "".join(
        b.item(svc, [p_str("Name", svc)])[1]
        for svc in [
            "Players",
            "MaterialService",
            "ReplicatedFirst",
            "ReplicatedStorage",
            "ServerStorage",
            "StarterGui",
            "StarterPack",
            "Teams",
            "SoundService",
        ]
    )

    xml = (
        '<roblox xmlns:xmime="http://www.w3.org/2005/05/xmlmime" '
        'xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" '
        'xsi:noNamespaceSchemaLocation="http://www.roblox.com/roblox.xsd" version="4">\n'
        f"{workspace_xml}\n"
        f"{lighting_xml}\n"
        f"{sss_xml}\n"
        f"{starter_player_xml}\n"
        f"{simple_services}\n"
        "</roblox>\n"
    )
    return xml, b


def validate_xml(path):
    tree = ET.parse(path)
    root = tree.getroot()
    refs = set()
    dup_refs = []
    class_counts = {}
    for item in root.iter("Item"):
        ref = item.attrib.get("referent")
        if ref in refs:
            dup_refs.append(ref)
        refs.add(ref)
        cls = item.attrib.get("class", "")
        class_counts[cls] = class_counts.get(cls, 0) + 1
    dangling = []
    for ref_el in root.iter("Ref"):
        target = (ref_el.text or "").strip()
        if target and target != "null" and target not in refs:
            dangling.append((ref_el.attrib.get("name"), target))
    assert not dup_refs, f"Duplicate referents found: {dup_refs[:5]}"
    assert not dangling, f"Dangling Ref targets found: {dangling[:5]}"
    return len(refs), class_counts


def main():
    os.makedirs(os.path.dirname(OUT_PATH), exist_ok=True)
    xml, builder = build_place()
    with open(OUT_PATH, "w", encoding="utf-8") as f:
        f.write(xml)
    total_items, class_counts = validate_xml(OUT_PATH)
    print(f"Wrote {OUT_PATH} ({len(xml):,} bytes)")
    print(f"Total XML <Item> instances: {total_items} across {len(class_counts)} classes")
    for bay, count in builder.station_counts.items():
        print(f"  {bay}: {count} stations")
    print("XML validation: OK (well-formed, unique referents, 0 dangling Refs)")


if __name__ == "__main__":
    main()
