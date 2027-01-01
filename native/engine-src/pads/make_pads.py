"""Turns two downloaded controller models into the small files the recorder draws.

  blender -b --factory-startup -P make_pads.py -- <model.glb> ps|xb <out.pad>

The models are by other people and free to change and share with credit (CC BY 4.0);
see CREDITS.txt. Changes made here: company logos and all pictures removed, our own
logo and button symbols added, pieces sorted into parts, hidden ones left out.
"""
import math
import struct
import sys

import bmesh
import bpy
import numpy as np
from mathutils import Matrix, Vector, geometry
from mathutils.bvhtree import BVHTree

SRC, KIND, OUT = sys.argv[sys.argv.index("--") + 1 :][:3]
# What a color belongs to, and what moves together. The recorder has the same lists.
SHELL, LOWER, BUTTONS, STICKS, DPAD, TRIGGERS, MIDDLE, SYMBOLS, LOGO, TRIM, DARK, ARROW = range(12)
BODY, A, B, X, Y, UP, DOWN, LEFT, RIGHT, LB, RB, LT, RT, LS, RS, VIEW, MENU, HOME, TOUCH, CROSS = range(20)

PARTS = {
    "ps": {
        0: (LOWER, BODY, 30000), 1: (SHELL, BODY, 30000), 2: (SHELL, BODY, 30000), 48: (SHELL, BODY, 30000),
        3: (MIDDLE, TOUCH, 30000), 4: (TRIM, BODY, 30000), 41: (TRIM, BODY, 30000),
        5: (STICKS, BODY, 30000), 6: (STICKS, BODY, 30000), 37: (DARK, BODY, 30000), 38: (DARK, BODY, 30000),
        8: (STICKS, RS, 30000), 9: (STICKS, LS, 30000),
        10: (DPAD, UP, 30000), 11: (DPAD, RIGHT, 30000), 12: (DPAD, DOWN, 30000), 13: (DPAD, LEFT, 30000),
        14: (DPAD, UP, 30000), 15: (DPAD, RIGHT, 30000), 16: (DPAD, DOWN, 30000), 17: (DPAD, LEFT, 30000),
        24: (BUTTONS, Y, 30000), 25: (BUTTONS, X, 30000), 26: (BUTTONS, A, 30000), 27: (BUTTONS, B, 30000),
        20: (TRIGGERS, LT, 30000), 21: (TRIGGERS, RT, 30000), 30: (TRIGGERS, LB, 30000), 31: (TRIGGERS, RB, 30000),
        39: (BUTTONS, MENU, 30000), 40: (BUTTONS, VIEW, 30000), 28: (DARK, BODY, 30000), 29: (DARK, BODY, 30000),
        36: (DARK, BODY, 30000), 44: (DARK, BODY, 30000), 45: (DARK, BODY, 30000), 46: (DARK, BODY, 30000),
    },
    "xb": {
        20: (LOWER, BODY, 30000), 21: (SHELL, BODY, 30000), 22: (LOWER, BODY, 30000), 23: (LOWER, BODY, 30000), 24: (LOWER, BODY, 30000),
        0: (BUTTONS, X, 30000), 1: (BUTTONS, A, 30000), 2: (BUTTONS, Y, 30000), 3: (BUTTONS, B, 30000),
        4: (BUTTONS, BODY, 30000), 5: (BUTTONS, MENU, 30000), 6: (BUTTONS, VIEW, 30000),
        18: (STICKS, BODY, 30000), 19: (STICKS, BODY, 30000), 25: (STICKS, LS, 30000), 34: (STICKS, RS, 30000),
        26: (MIDDLE, BODY, 30000), 27: (TRIGGERS, LB, 30000), 28: (TRIGGERS, RB, 30000), 29: (TRIGGERS, LT, 30000), 30: (TRIGGERS, RT, 30000),
        31: (DARK, BODY, 30000), 32: (DARK, BODY, 30000), 33: (DARK, BODY, 30000),
    },
}[KIND]


def pieces():
    """Every loose piece, facing the viewer: x right, y up, z towards them, 2 wide."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.ops.import_scene.gltf(filepath=SRC)
    turn = ((-1, 0, 0, 0), (0, 0, 1, 0), (0, 1, 0, 0), (0, 0, 0, 1))
    if KIND == "xb":
        turn = ((1, 0, 0, 0), (0, 0, 1, 0), (0, -1, 0, 0), (0, 0, 0, 1))
    turn = Matrix(turn)
    made = [o for o in bpy.context.scene.objects if o.type == "MESH"]
    pts = [turn @ o.matrix_world @ v.co for o in made for v in o.data.vertices]
    lo, hi = Vector(map(min, zip(*pts))), Vector(map(max, zip(*pts)))
    fit = Matrix.Scale(2 / (hi.x - lo.x), 4) @ Matrix.Translation(-(lo + hi) / 2) @ turn
    rows = []
    for o in made:
        me = o.data.copy()
        me.transform(fit @ o.matrix_world)
        bm = bmesh.new()
        bm.from_mesh(me)
        bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=2e-5)
        bm.to_mesh(me)
        n = bpy.data.objects.new(o.name, me)
        bpy.context.scene.collection.objects.link(n)
        bpy.ops.object.select_all(action="DESELECT")
        n.select_set(True)
        bpy.context.view_layer.objects.active = n
        bpy.ops.mesh.separate(type="LOOSE")
        for p in bpy.context.selected_objects:
            p.data.materials.clear()
            rows.append((o.name, -len(p.data.polygons), tuple(min(v.co[k] for v in p.data.vertices) for k in range(3)), p))
    return [r[3] for r in sorted(rows, key=lambda r: (r[0].replace("_TT_checker_1024x1024_UV_GRID", ""), r[1]))]


def thin(o, most):
    n = len(o.data.polygons)
    if n > most:
        m = o.modifiers.new("d", "DECIMATE")
        m.ratio = most / n
        dg = bpy.context.evaluated_depsgraph_get()
        me = bpy.data.meshes.new_from_object(o.evaluated_get(dg))
        o.modifiers.clear()
        o.data = me


verts, tris, index = [], [], {}


def corner(p, n, slot, bone):
    k = (*(round(c * 30000) for c in p), *(round(c * 2000) for c in n), slot, bone)
    if k not in index:
        index[k] = len(verts)
        verts.append((p.copy(), n.copy(), slot, bone))
    return index[k]


def add(me, slot, bone, smooth=40):
    me.polygons.foreach_set("use_smooth", [True] * len(me.polygons))
    me.set_sharp_from_angle(angle=math.radians(smooth))
    me.calc_loop_triangles()
    ns = me.corner_normals
    for t in me.loop_triangles:
        b = bone
        tris.append([corner(me.vertices[me.loops[l].vertex_index].co, Vector(ns[l].vector), slot, b) for l in t.loops])


all_pieces = pieces()
CENTER, FACING = {}, {}
trees = {}


def about(bone, obs, facing=None):
    vs = [v.co for o in obs for v in o.data.vertices]
    lo, hi = Vector(map(min, zip(*vs))), Vector(map(max, zip(*vs)))
    CENTER[bone] = tuple((lo + hi) / 2)
    if facing is None:
        facing = Vector()
        for o in obs:
            for p in o.data.polygons:
                if p.normal.z > 0.6:
                    facing += p.normal * p.area
    FACING[bone] = tuple(Vector(facing).normalized())
    return lo, hi


by_bone = {}
for i, (slot, bone, most) in PARTS.items():
    by_bone.setdefault(bone, []).append(all_pieces[i])
for bone, obs in by_bone.items():
    if bone != BODY:
        about(bone, obs)
for bone in (LS, RS):  # the way the stick stands, and the point it turns around
    vs = [v.co for o in by_bone[bone] for v in o.data.vertices]
    lo, hi = min(v.z for v in vs), max(v.z for v in vs)
    top = [v for v in vs if v.z > hi - (hi - lo) * 0.12]
    low = [v for v in vs if v.z < lo + (hi - lo) * 0.12]
    t, l = sum(top, Vector()) / len(top), sum(low, Vector()) / len(low)
    way, turns_at = Vector((0, 0, 1)), l - Vector((0, 0, 0.03))
    if KIND == "xb":
        # It is round, so the way it stands is the one direction that differs from the others.
        pts = np.array([tuple(v) for v in vs])
        pts = np.unique(pts.round(4), axis=0)
        mid = (pts.max(0) + pts.min(0)) / 2
        for _ in range(4):  # the middle of its rings, whatever number of points they have
            sizes, axes = np.linalg.eigh(np.cov((pts - mid).T))
            best = 0 if sizes[1] - sizes[0] > sizes[2] - sizes[1] else 2
            d = axes[:, best] * np.sign(axes[2, best])
            side = (pts - mid) - np.outer((pts - mid) @ d, d)
            far = side[(pts - mid) @ d > 0.03]  # the cap is whole all around
            mid = mid + (far.max(0) + far.min(0)) / 2
        way = Vector(d).normalized()
        mid = Vector(mid)
        along = lambda v: (v - mid).dot(way)
        off = lambda v: (v - mid) - way * along(v)
        # The skirt becomes part of a ball around the point it turns on, so it slides under
        # the rim instead of coming out of it, and the stem gets shorter.
        foot = max(along(v) for v in vs if off(v).length > 0.12 and along(v) < 0)
        print("STICK", bone, tuple(way), "foot", foot, "top", max(along(v) for v in vs))
        ball, high = 0.2, foot + 0.004
        turns_at = mid + way * (high - math.sqrt(ball ** 2 - 0.116 ** 2))
        for o in by_bone[bone]:
            for v in o.data.vertices:
                a, s = along(v.co), off(v.co)
                if a < foot + 0.0225 and s.length > 0.03:
                    r = min(s.length * 1.1, 0.17)
                    s = s.normalized() * r
                    v.co = turns_at + s + way * math.sqrt(ball ** 2 - r * r)
                else:
                    # Low in its well and a little narrower, so it stays inside when it is pushed over.
                    v.co = mid + s * 0.94 + way * (a - 0.058)
            o.data.update()
    CENTER[bone], FACING[bone] = tuple(turns_at), tuple(way)
for bone in (LT, RT, LB, RB):  # they swing around their upper front edge
    vs = [v.co for o in by_bone[bone] for v in o.data.vertices]
    CENTER[bone] = (sum(v.x for v in vs) / len(vs), max(v.y for v in vs) - 0.05, max(v.z for v in vs))
    FACING[bone] = (0, 1, 0)

whole = []
for i, (slot, bone, most) in PARTS.items():
    o = all_pieces[i]
    trees.setdefault(bone, []).append(BVHTree.FromPolygons([v.co for v in o.data.vertices], [p.vertices for p in o.data.polygons]))
    thin(o, most)
    add(o.data, slot, bone)


def round_button(center, facing, r, high, slot, bone, rings=None):
    """A plain domed button."""
    f = Vector(facing).normalized()
    turn = f.to_track_quat("Z", "Y").to_matrix()
    bm = bmesh.new()
    rings = rings or [(r, -0.05), (r, high * 0.35), (r * 0.965, high * 0.7), (r * 0.9, high * 0.9), (r * 0.6, high * 1.02), (r * 0.3, high * 1.06)]
    N, rows = 64, []
    for q, z in rings:
        rows.append([bm.verts.new(Vector(center) + turn @ Vector((q * math.cos(2 * math.pi * k / N), q * math.sin(2 * math.pi * k / N), z))) for k in range(N)])
    for a, b in zip(rows, rows[1:]):
        for k in range(N):
            bm.faces.new((a[k], a[(k + 1) % N], b[(k + 1) % N], b[k]))
    bm.faces.new(rows[-1])
    me = bpy.data.meshes.new("home")
    bm.to_mesh(me)
    trees[bone] = [BVHTree.FromPolygons([v.co for v in me.vertices], [p.vertices for p in me.polygons])]
    CENTER[bone], FACING[bone] = tuple(center), tuple(f)
    add(me, slot, bone)


if KIND == "xb":
    lo, hi = about(HOME, [all_pieces[7]])
    HOME_R = 0.078
    round_button(Vector(CENTER[HOME]) + Vector(FACING[HOME]) * 0.0, FACING[HOME], HOME_R, 0.022, BUTTONS, HOME)
else:
    about(HOME, [all_pieces[23]])
    hit = BVHTree.FromPolygons([v.co for v in all_pieces[0].data.vertices], [p.vertices for p in all_pieces[0].data.polygons]).ray_cast(Vector((0.085, CENTER[HOME][1], 1)), Vector((0, 0, -1)))
    HOME_R = 0.076
    round_button(Vector((0, CENTER[HOME][1], hit[0].z)), hit[1], HOME_R, 0.02, MIDDLE, HOME)


def stamp(shapes, bone, size, slot, lift=0.004, onto=None, at=None):
    """Lays flat shapes (lists of corners, 1 high) on the top of a button."""
    f = Vector(FACING[bone])
    turn = f.to_track_quat("Z", "Y").to_matrix()
    # Upright for the viewer, however the button leans.
    up = (Vector((0, 1, 0)) - f * f.y).normalized()
    turn = Matrix((up.cross(f), up, f)).transposed()
    c = Vector(at or CENTER[bone])
    for s in shapes:
        bm = bmesh.new()
        flat = [Vector((x, y, 0)) for x, y in s]
        vs = [bm.verts.new(p) for p in flat]
        for t in geometry.tessellate_polygon([flat]):
            try:
                bm.faces.new([vs[k] for k in t])
            except ValueError:
                pass
        for _ in range(3):
            long = [e for e in bm.edges if e.calc_length() * size > 0.02]
            if long:
                bmesh.ops.subdivide_edges(bm, edges=long, cuts=1)
        bmesh.ops.triangulate(bm, faces=bm.faces)
        bm.normal_update()
        pos, nor = {}, {}
        for v in bm.verts:
            p = c + turn @ (v.co * size) + f * 0.25
            best = None
            for t in trees[onto if onto is not None else bone]:
                h = t.ray_cast(p, -f)
                if h[0] and (best is None or h[3] < best[3]):
                    best = h
            if best:
                n = best[1] if best[1].dot(f) > 0 else -best[1]
                pos[v], nor[v] = best[0] + f * lift, (n + f).normalized()
        b2 = bone if bone != CROSS else None
        for face in bm.faces:
            if all(v in pos for v in face.verts):
                q = list(face.verts)
                if (pos[q[1]] - pos[q[0]]).cross(pos[q[2]] - pos[q[0]]).dot(f) < 0:
                    q.reverse()
                tris.append([corner(pos[v], nor[v], slot, b2 if b2 is not None else BODY) for v in q])


def disc(x, y, r, n=20):
    return [(x + r * math.cos(2 * math.pi * k / n), y + r * math.sin(2 * math.pi * k / n)) for k in range(n)]


def stroke(pts, w, closed=False):
    out = [disc(x, y, w / 2) for x, y in pts]
    for (x0, y0), (x1, y1) in zip(pts, pts[1:] + pts[:1] if closed else pts[1:]):
        l = math.hypot(x1 - x0, y1 - y0)
        dx, dy = (y1 - y0) / l * w / 2, -(x1 - x0) / l * w / 2
        out.append([(x0 + dx, y0 + dy), (x1 + dx, y1 + dy), (x1 - dx, y1 - dy), (x0 - dx, y0 - dy)])
    return out


W = 0.15
if KIND == "ps":
    marks = {
        Y: stroke([(0, 0.56), (-0.56, -0.38), (0.56, -0.38)], W, True),
        A: stroke([(-0.42, -0.42), (0.42, 0.42)], W) + stroke([(-0.42, 0.42), (0.42, -0.42)], W),
        X: stroke([(-0.44, -0.44), (0.44, -0.44), (0.44, 0.44), (-0.44, 0.44)], W, True),
        B: stroke(disc(0, 0, 0.5, 40), W, True),
    }
    for b, s in marks.items():
        stamp(s, b, 0.062, SYMBOLS)
    for b, a in ((UP, 90), (RIGHT, 0), (DOWN, -90), (LEFT, 180)):
        q = math.radians(a)
        t = [(0.45, 0), (-0.3, 0.42), (-0.3, -0.42)]
        stamp([[(x * math.cos(q) - y * math.sin(q), x * math.sin(q) + y * math.cos(q)) for x, y in t]], b, 0.04, SYMBOLS,
              at=Vector(CENTER[b]) + Vector((math.cos(q), math.sin(q), 0)) * 0.025)
else:
    w = 0.19
    bowl = lambda cy, r: [(0.02 + r * math.cos(math.radians(a)), cy + r * math.sin(math.radians(a))) for a in range(90, -91, -15)]
    marks = {
        A: stroke([(-0.42, -0.55), (0, 0.55), (0.42, -0.55)], w) + stroke([(-0.27, -0.2), (0.27, -0.2)], w),
        X: stroke([(-0.36, -0.55), (0.36, 0.55)], w) + stroke([(-0.36, 0.55), (0.36, -0.55)], w),
        Y: stroke([(-0.38, 0.55), (0, 0.02), (0.38, 0.55)], w) + stroke([(0, 0.02), (0, -0.55)], w),
        B: stroke([(-0.3, -0.55), (-0.3, 0.55)] + bowl(0.29, 0.26) + [(-0.3, 0.03)], w) + stroke([(-0.3, 0.03)] + bowl(-0.25, 0.3) + [(-0.3, -0.55)], w),
    }
    for b, s in marks.items():
        stamp(s, b, 0.074, SYMBOLS)
    stamp([l for y in (-0.3, 0, 0.3) for l in stroke([(-0.4, y), (0.4, y)], 0.13)], MENU, 0.04, SYMBOLS)
    sq = lambda x, y: stroke([(x, y), (x + 0.5, y), (x + 0.5, y + 0.5), (x, y + 0.5)], 0.12, True)
    stamp(sq(-0.42, -0.1) + sq(-0.1, -0.42), VIEW, 0.04, SYMBOLS)
    # A dished disc with a raised cross.
    lo, hi = about(CROSS, [all_pieces[35]])
    R = (hi.x - lo.x) / 2
    round_button(Vector(CENTER[CROSS]), FACING[CROSS], R, 0, DPAD, CROSS,
                 [(R, -0.08), (R, 0.024), (R - 0.004, 0.03), (R - 0.011, 0.032), (R - 0.018, 0.03), (R * 0.8, 0.02), (R * 0.5, 0.013), (R * 0.2, 0.01)])
    c, arm, far = Vector(CENTER[CROSS]), 0.042, 0.125
    f = Vector(FACING[CROSS])
    tree = trees[CROSS][0]
    top = tree.ray_cast(c + f * 0.3 + Vector((far * 0.9, 0, 0)), -f)[0] or c
    base = (top - c).dot(f)
    for b, a in ((RIGHT, 0), (UP, 90), (LEFT, 180), (DOWN, 270)):
        q = math.radians(a)
        bm = bmesh.new()
        ring = [(0, 0), (arm, -arm), (far - 0.012, -arm), (far, -arm + 0.012), (far, arm - 0.012), (far - 0.012, arm), (arm, arm)]
        def put(x, y, z, k=1.0):
            x, y = x * k, y * k
            z += 0.016
            return c + Vector((x * math.cos(q) - y * math.sin(q), x * math.sin(q) + y * math.cos(q), 0)) + f * (base + z)
        lowr = [bm.verts.new(put(x, y, -0.04)) for x, y in ring]
        mid = [bm.verts.new(put(x, y, 0.022)) for x, y in ring]
        topr = [bm.verts.new(put(x - (0.006 if x > 0.05 else 0), y * 0.88 if x > 0.05 else y, 0.03 if x else 0.018)) for x, y in ring]
        for u, v in ((lowr, mid), (mid, topr)):
            for k in range(1, len(ring) - 1):
                bm.faces.new((u[k], u[k + 1], v[k + 1], v[k]))
        for k in range(1, len(ring) - 1):
            bm.faces.new((topr[0], topr[k], topr[k + 1]))
        CENTER[b], FACING[b] = tuple(put(far * 0.65, 0, 0.03)), tuple(f)
        me = bpy.data.meshes.new("arm")
        bm.to_mesh(me)
        add(me, DPAD, b, 30)

# Our logo, 138 wide and 160 high in the program.
k = lambda x, y: ((x - 69) / 160, (80 - y) / 160)
logo_bowl = [k(0, 0), k(77, 0)] + [k(77 + 56 * math.sin(math.radians(a)), 56 - 56 * math.cos(math.radians(a))) for a in range(9, 180, 9)] + [k(77, 112), k(0, 112)]
stamp([logo_bowl, [k(0, 100), k(42, 100), k(42, 160), k(0, 160)], [k(58, 110), k(104, 106), k(138, 160), k(90, 160)]], HOME, HOME_R * 1.12, LOGO)
stamp([[k(36, 57), k(87, 28), k(87, 86)]], HOME, HOME_R * 1.12, ARROW, lift=0.0065)

# What nobody can see from any angle the program allows is left out. A piece that moves
# is only hidden by itself.
looks = []
for tilt in (-20, 5, 28, 50, 70):
    for turn in (-60, -30, 0, 30, 60):
        m = Matrix.Rotation(math.radians(tilt), 3, "X") @ Matrix.Rotation(math.radians(turn), 3, "Y")
        looks.append(m.transposed() @ Vector((0, 0, 1)))
FLAT = (SYMBOLS, LOGO, ARROW)
keep, groups = [False] * len(tris), {}
for i, t in enumerate(tris):
    if verts[t[0]][2] in FLAT:
        keep[i] = True
    else:
        groups.setdefault(verts[t[0]][3], []).append(i)
for ids in groups.values():
    tree = BVHTree.FromPolygons([v[0] for v in verts], [tris[i] for i in ids])
    if verts[tris[ids[0]][0]][3] == BODY:
        body_tree = tree
    near = {}
    for i in ids:
        p, q, r = (verts[k][0] for k in tris[i])
        n = (q - p).cross(r - p)
        if n.length < 1e-12:
            continue
        n.normalize()
        c = (p + q + r) / 3
        for d in looks:
            k = n.dot(d)
            if k > -0.02 and not tree.ray_cast(c + n * 0.0006 + d * 0.0006, d, 4)[0]:
                keep[i] = True
                break
        for v in tris[i]:
            near.setdefault(v, []).append(i)
    for _ in range(2):  # and what touches it, so no edge frays
        seen = {v for i in ids if keep[i] for v in tris[i]}
        for v in seen:
            for i in near.get(v, ()):
                keep[i] = True
# The inside of the body behind every opening stays too, dark, so nothing shines through
# next to a part that moves.
inside = {}
for i in groups[BODY]:
    if keep[i]:
        continue
    p, q, r = (verts[k][0] for k in tris[i])
    n = (q - p).cross(r - p)
    if n.length < 1e-12:
        continue
    c = (p + q + r) / 3
    spots = [c] + [c + (x - c) * 0.9 for x in (p, q, r, (p + q) / 2, (q + r) / 2, (r + p) / 2)]
    if any(not body_tree.ray_cast(s + d * 0.0006, d, 4)[0] for d in looks if n.dot(d) < 0 for s in spots):
        inside[i] = True
beside = {}
for i in groups[BODY]:
    for v in tris[i]:
        beside.setdefault(tuple(round(x * 30000) for x in verts[v][0]), []).append(i)
for _ in range(2):  # and what touches it
    for i in list(inside):
        for v in tris[i]:
            inside.update((j, True) for j in beside[tuple(round(x * 30000) for x in verts[v][0])] if not keep[j])
print("INSIDE", len(inside))
def turned(k):
    if k not in back:
        p, n, _, bone = verts[k]
        back[k] = len(verts)
        verts.append((p, -n, DARK, bone))
    return back[k]
def dark(k):
    p, n, _, bone = verts[k]
    verts.append((p, n, DARK, bone))
    return len(verts) - 1
back = {}
for i in inside:
    keep[i] = True
    tris[i] = [turned(k) for k in reversed(tris[i])]
# Deep in the wells of the sticks everything is dark, also a white shell.
whole_tree = BVHTree.FromPolygons([v[0] for v in verts], tris)
for i in groups[BODY]:
    if not keep[i] or verts[tris[i][0]][2] == DARK:
        continue
    p, q, r = (verts[k][0] for k in tris[i])
    n, c = (q - p).cross(r - p), (p + q + r) / 3
    if n.length < 1e-12 or min((c.xy - Vector(CENTER[s]).xy).length for s in (LS, RS)) > 0.16:
        continue
    n.normalize()
    if all(n.dot(d) < -0.02 or whole_tree.ray_cast(c + n * 0.0006 + d * 0.0006, d, 4)[0] for d in looks):
        tris[i] = [dark(k) for k in tris[i]]
print("KEPT", sum(keep), "of", len(tris))
tris = [t for t, k in zip(tris, keep) if k]

# Soft shade from everything around, as a picture laid over the whole model.
solid = [t for t in tris if verts[t[0]][2] not in FLAT]
used = sorted({v for t in solid for v in t})
new = {v: i for i, v in enumerate(used)}
me = bpy.data.meshes.new("all")
me.from_pydata([verts[v][0] for v in used], [], [[new[v] for v in t] for t in solid])
me.normals_split_custom_set_from_vertices([verts[v][1] for v in used])
ob = bpy.data.objects.new("all", me)
for o in list(bpy.context.scene.objects):
    bpy.data.objects.remove(o)
sc = bpy.context.scene
sc.collection.objects.link(ob)
bpy.context.view_layer.objects.active = ob
ob.select_set(True)
# Joined by place only for the cutting, so parts stay in one piece on the picture.
bpy.ops.object.mode_set(mode="EDIT")
bpy.ops.mesh.select_all(action="SELECT")
bpy.ops.uv.smart_project(angle_limit=math.radians(70), island_margin=0.002, area_weight=0.3)
bpy.ops.object.mode_set(mode="OBJECT")
SIZE = 2048
img = bpy.data.images.new("ao", SIZE, SIZE, float_buffer=False, is_data=True)
mat = bpy.data.materials.new("m")
mat.use_nodes = True
node = mat.node_tree.nodes.new("ShaderNodeTexImage")
node.image = img
mat.node_tree.nodes.active = node
me.materials.append(mat)
sc.render.engine = "CYCLES"
sc.cycles.samples = 96
if sc.world is None:
    sc.world = bpy.data.worlds.new("w")
sc.world.light_settings.distance = 0.3
sc.render.bake.margin = 6
bpy.ops.object.bake(type="AO")
img.filepath_raw = OUT + ".png"
img.file_format = "PNG"
img.save()

uvs = me.uv_layers.active.data
corners, out, ids = [], [], {}
def put_out(v, uv):
    k = (v, round(uv[0] * 65535), round(uv[1] * 65535))
    if k not in ids:
        ids[k] = len(out)
        out.append(k)
    corners.append(ids[k])
for p, t in zip(me.polygons, solid):
    for l, v in zip(p.loop_indices, t):
        put_out(v, uvs[l].uv)
for t in tris:
    if verts[t[0]][2] in FLAT:
        for v in t:
            put_out(v, (0, 0))

with open(OUT, "wb") as f:
    f.write(struct.pack("<4sIII", b"PAD2", len(out), len(corners), 20))
    for b in range(20):
        f.write(struct.pack("<6f", *CENTER.get(b, (0, 0, 0)), *FACING.get(b, (0, 0, 1))))
    for v, x, y in out:
        p, n, slot, bone = verts[v]
        f.write(struct.pack("<8h2H4B", *(round(c * 30000) for c in p), 0, *(max(-32767, min(32767, round(c * 32767))) for c in n), 0, x, 65535 - y, slot, bone, 0, 0))
    f.write(np.array(corners, "<u4").tobytes())
print("PAD", KIND, len(out), "points", len(corners) // 3, "triangles")
