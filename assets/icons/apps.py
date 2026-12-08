import math
import sys

import bpy
from mathutils import Vector

out, app = sys.argv[sys.argv.index("--") + 1 : sys.argv.index("--") + 3]
size = 256

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
try:
    scene.render.engine = "CYCLES"
    scene.cycles.samples = 128
    scene.cycles.use_denoising = True
    scene.cycles.device = "CPU"
except (TypeError, AttributeError):
    pass
scene.render.resolution_x = size
scene.render.resolution_y = size
scene.render.film_transparent = False
scene.render.image_settings.file_format = "PNG"
scene.render.image_settings.color_mode = "RGB"
scene.render.image_settings.compression = 100
for vt in ("Standard", "AgX"):
    try:
        scene.view_settings.view_transform = vt
        break
    except TypeError:
        continue

world = bpy.data.worlds.new("w")
scene.world = world
world.use_nodes = True
bg = next(n for n in world.node_tree.nodes if n.type == "BACKGROUND")
bg.inputs[0].default_value = (0.9, 0.92, 0.95, 1)
bg.inputs[1].default_value = 0.22


def principled(m):
    return next(n for n in m.node_tree.nodes if n.type == "BSDF_PRINCIPLED")


def material(name, color, rough=0.4, metal=0.0, coat=0.0, emit=0.0, glass=0.0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    p = principled(m)
    p.inputs["Base Color"].default_value = (*color, 1)
    p.inputs["Roughness"].default_value = rough
    p.inputs["Metallic"].default_value = metal
    for key in ("Coat Weight", "Clearcoat"):
        if key in p.inputs:
            p.inputs[key].default_value = coat
    if emit:
        for key in ("Emission Color", "Emission"):
            if key in p.inputs:
                p.inputs[key].default_value = (*color, 1)
                break
        if "Emission Strength" in p.inputs:
            p.inputs["Emission Strength"].default_value = emit
    if glass:
        for key in ("Transmission Weight", "Transmission"):
            if key in p.inputs:
                p.inputs[key].default_value = glass
                break
    return m


def backdrop(top, bottom):
    m = bpy.data.materials.new("backdrop")
    m.use_nodes = True
    nodes, links = m.node_tree.nodes, m.node_tree.links
    p = principled(m)
    p.inputs["Roughness"].default_value = 0.85
    coords = nodes.new("ShaderNodeTexCoord")
    sep = nodes.new("ShaderNodeSeparateXYZ")
    span = nodes.new("ShaderNodeMapRange")
    span.inputs["From Min"].default_value = -1.2
    span.inputs["From Max"].default_value = 1.2
    ramp = nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].color = (*bottom, 1)
    ramp.color_ramp.elements[1].color = (*top, 1)
    links.new(coords.outputs["Object"], sep.inputs[0])
    links.new(sep.outputs["Y"], span.inputs["Value"])
    links.new(span.outputs["Result"], ramp.inputs["Fac"])
    links.new(ramp.outputs["Color"], p.inputs["Base Color"])
    bpy.ops.mesh.primitive_plane_add(size=6, location=(0, 0, 0))
    plane = bpy.context.object
    plane.data.materials.append(m)


def box(loc, dims, mat, bevel=0.03, rot=0.0):
    bpy.ops.mesh.primitive_cube_add(size=1, location=loc)
    o = bpy.context.object
    o.scale = dims
    o.rotation_euler = (0, 0, math.radians(rot))
    bpy.ops.object.transform_apply(scale=True)
    if bevel:
        b = o.modifiers.new("bevel", "BEVEL")
        b.width = bevel
        b.segments = 6
        b.limit_method = "NONE"
        bpy.ops.object.shade_smooth()
    o.data.materials.append(mat)
    return o


def cylinder(loc, radius, depth, mat, rot=(0, 0, 0), verts=48, r2=None, smooth=True):
    if r2 is None:
        bpy.ops.mesh.primitive_cylinder_add(vertices=verts, radius=radius, depth=depth, location=loc, rotation=rot)
    else:
        bpy.ops.mesh.primitive_cone_add(vertices=verts, radius1=radius, radius2=r2, depth=depth, location=loc, rotation=rot)
    o = bpy.context.object
    if smooth:
        bpy.ops.object.shade_smooth()
    o.data.materials.append(mat)
    return o


def sphere(loc, radius, mat, scale=(1, 1, 1)):
    bpy.ops.mesh.primitive_uv_sphere_add(segments=48, ring_count=24, radius=radius, location=loc)
    o = bpy.context.object
    o.scale = scale
    bpy.ops.object.shade_smooth()
    o.data.materials.append(mat)
    return o


def text(body, loc, size_, mat, depth=0.01, rot=0.0):
    bpy.ops.object.text_add(location=loc, rotation=(0, 0, math.radians(rot)))
    o = bpy.context.object
    o.data.body = body
    o.data.size = size_
    o.data.extrude = depth
    o.data.align_x = "CENTER"
    o.data.align_y = "CENTER"
    o.data.materials.append(mat)
    return o


def along(start, end):
    a, b = Vector(start), Vector(end)
    d = b - a
    rot = d.to_track_quat("Z", "Y").to_euler()
    return (a + b) / 2, d.length, rot


def rod(start, end, radius, mat, verts=48, r2=None):
    mid, length, rot = along(start, end)
    return cylinder(mid, radius, length, mat, rot=rot, verts=verts, r2=r2)


def calculator():
    backdrop((0.16, 0.17, 0.19), (0.05, 0.05, 0.06))
    glass = material("display", (0.02, 0.025, 0.03), 0.15, coat=1.0)
    digits = material("digits", (0.95, 0.97, 1.0), 0.3, emit=2.5)
    light = material("light", (0.62, 0.64, 0.68), 0.35, coat=0.6)
    dark = material("dark", (0.22, 0.23, 0.25), 0.4, coat=0.6)
    orange = material("orange", (1.0, 0.42, 0.04), 0.3, coat=0.8)
    box((0, 0.6, 0.05), (1.62, 0.5, 0.1), glass, 0.04)
    text("3.14", (0.28, 0.6, 0.105), 0.36, digits, 0.004)
    cols = (-0.6, -0.2, 0.2, 0.6)
    rows = (0.12, -0.28, -0.68)
    for r, y in enumerate(rows):
        for c, x in enumerate(cols):
            mat = orange if c == 3 else (dark if r == 0 else light)
            box((x, y, 0.06), (0.33, 0.33, 0.12), mat, 0.06)
    white = material("glyph", (1, 1, 1), 0.4)
    bar = (0.16, 0.035, 0.01)
    for y, bars in zip(rows, ([(0, 0, 0), (0, 0, 90)], [(0, 0, 0)], [(0, 0.035, 0), (0, -0.035, 0)])):
        for dx, dy, r in bars:
            box((0.6 + dx, y + dy, 0.125), bar, white, 0.0, rot=r)


def textedit():
    backdrop((0.62, 0.80, 0.98), (0.20, 0.47, 0.90))
    paper = material("paper", (0.97, 0.97, 0.95), 0.7)
    ink = material("ink", (0.30, 0.32, 0.36), 0.6)
    accent = material("accent", (0.15, 0.45, 0.95), 0.5)
    sheet = box((-0.08, 0.04, 0.02), (1.25, 1.58, 0.03), paper, 0.01, rot=-6)
    lines = [(0.95, accent), (0.0, None), (0.98, ink), (0.9, ink), (0.97, ink), (0.62, ink), (0.0, None), (0.94, ink), (0.85, ink), (0.5, ink)]
    for i, (w, mat) in enumerate(lines):
        if not mat:
            continue
        y = 0.6 - i * 0.13
        x0 = -0.58
        width = 1.0 * w
        local = Vector((x0 + width / 2, y, 0))
        local.rotate(sheet.rotation_euler)
        box((local.x - 0.08, local.y + 0.04, 0.04), (width, 0.045 if mat is ink else 0.07, 0.006), mat, 0.0, rot=-6)
    yellow = material("pencil", (1.0, 0.74, 0.12), 0.35, coat=0.5)
    wood = material("wood", (0.93, 0.76, 0.52), 0.6)
    lead = material("lead", (0.12, 0.12, 0.14), 0.3, metal=0.4)
    metal = material("ferrule", (0.80, 0.80, 0.82), 0.25, metal=1.0)
    pink = material("eraser", (0.98, 0.55, 0.60), 0.6)
    a, b = Vector((0.88, 0.95, 0.16)), Vector((-0.05, -0.55, 0.16))
    d = (b - a).normalized()
    body_end = b - d * 0.26
    rod(a + d * 0.2, body_end, 0.085, yellow, verts=6)
    rod(a + d * 0.06, a + d * 0.2, 0.087, metal)
    rod(a - d * 0.06, a + d * 0.06, 0.082, pink)
    rod(body_end, b - d * 0.07, 0.085, wood, verts=48, r2=0.025)
    rod(b - d * 0.07, b, 0.025, lead, verts=32, r2=0.002)


def photo(center, rot, sky_top, sky_bottom, near, far):
    frame = material("frame%.2f" % rot, (0.98, 0.98, 0.97), 0.55)
    box((center[0], center[1], 0.03), (1.16, 0.92, 0.04), frame, 0.012, rot=rot)
    m = bpy.data.materials.new("sky%.2f" % rot)
    m.use_nodes = True
    nodes, links = m.node_tree.nodes, m.node_tree.links
    p = principled(m)
    p.inputs["Roughness"].default_value = 0.4
    coords = nodes.new("ShaderNodeTexCoord")
    sep = nodes.new("ShaderNodeSeparateXYZ")
    ramp = nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].color = (*sky_bottom, 1)
    ramp.color_ramp.elements[1].color = (*sky_top, 1)
    span = nodes.new("ShaderNodeMapRange")
    span.inputs["From Min"].default_value = -0.5
    span.inputs["From Max"].default_value = 0.5
    links.new(coords.outputs["Generated"], sep.inputs[0])
    links.new(sep.outputs["Y"], span.inputs["Value"])
    links.new(span.outputs["Result"], ramp.inputs["Fac"])
    links.new(ramp.outputs["Color"], p.inputs["Base Color"])
    inner = box((center[0], center[1], 0.052), (1.02, 0.78, 0.004), m, 0.0, rot=rot)
    sun = material("sun%.2f" % rot, (1.0, 0.86, 0.35), 0.4, emit=1.2)

    def place(dx, dy, z):
        v = Vector((dx, dy, 0))
        v.rotate(inner.rotation_euler)
        return (center[0] + v.x, center[1] + v.y, z)

    cylinder(place(0.27, 0.2, 0.0555), 0.085, 0.002, sun)
    for dx, dy, r, s, z, mat in ((-0.15, -0.113, 0.345, 0.966, 0.0575, far), (0.25, -0.16, 0.276, 0.87, 0.0595, near)):
        bpy.ops.mesh.primitive_cone_add(vertices=3, radius1=r, depth=0.002, location=place(dx, dy, z))
        h = bpy.context.object
        h.rotation_euler = (0, 0, math.radians(rot))
        h.scale = (1.0, s, 1.0)
        h.data.materials.append(mat)
    box(place(0, -0.33, 0.0615), (1.02, 0.12, 0.002), near, 0.0, rot=rot)


def preview():
    backdrop((0.80, 0.86, 0.98), (0.40, 0.50, 0.92))
    far = material("far", (0.25, 0.55, 0.42), 0.6)
    near = material("near", (0.12, 0.40, 0.28), 0.6)
    photo((0.12, 0.2), 9, (0.99, 0.72, 0.55), (0.98, 0.45, 0.42), near, far)
    for o in list(bpy.context.scene.objects):
        if o.name.startswith("Cube") or o.name.startswith("Cone") or o.name.startswith("Cylinder"):
            o.location.z -= 0.035
    photo((-0.1, -0.08), -7, (0.35, 0.62, 0.98), (0.78, 0.90, 1.0), near, far)
    rim = material("rim", (0.10, 0.11, 0.13), 0.25, metal=0.6, coat=0.6)
    lens = material("lens", (0.85, 0.93, 1.0), 0.02, glass=1.0)
    bpy.ops.mesh.primitive_torus_add(major_radius=0.23, minor_radius=0.035, major_segments=96, minor_segments=24, location=(0.36, -0.36, 0.22))
    ring = bpy.context.object
    bpy.ops.object.shade_smooth()
    ring.data.materials.append(rim)
    cylinder((0.36, -0.36, 0.22), 0.22, 0.02, lens)
    rod((0.54, -0.54, 0.22), (0.78, -0.78, 0.22), 0.045, rim)


def sketch():
    backdrop((0.99, 0.95, 0.86), (0.93, 0.80, 0.62))
    paints = [((-0.55, 0.45), (0.95, 0.18, 0.20)), ((-0.12, 0.62), (1.0, 0.75, 0.10)), ((0.36, 0.55), (0.20, 0.72, 0.35)), ((0.66, 0.18), (0.18, 0.42, 0.95)), ((-0.62, -0.05), (0.62, 0.28, 0.85))]
    for (x, y), c in paints:
        sphere((x, y, 0.0), 0.2, material("paint%.2f" % x, c, 0.12, coat=1.0), scale=(1.0, 0.92, 0.32))
    wood = material("handle", (0.55, 0.28, 0.12), 0.35, coat=0.7)
    metal = material("ferrule", (0.82, 0.82, 0.85), 0.2, metal=1.0)
    hair = material("bristles", (0.22, 0.20, 0.18), 0.6)
    tip = material("tip", (0.18, 0.42, 0.95), 0.15, coat=1.0)
    a, b = Vector((0.85, -0.85, 0.12)), Vector((-0.2, 0.18, 0.12))
    d = (b - a).normalized()
    f0 = b - d * 0.42
    rod(a, f0, 0.07, wood, r2=0.05)
    rod(f0, f0 + d * 0.18, 0.06, metal)
    rod(f0 + d * 0.18, b - d * 0.1, 0.065, hair, r2=0.05)
    rod(b - d * 0.1, b, 0.05, tip, r2=0.012)


def mines():
    backdrop((0.38, 0.47, 0.60), (0.16, 0.21, 0.32))
    tile = material("tile", (0.80, 0.83, 0.88), 0.35, coat=0.4)
    open_ = material("open", (0.55, 0.60, 0.68), 0.6)
    for i in range(4):
        for j in range(4):
            x, y = -0.75 + i * 0.5, -0.75 + j * 0.5
            revealed = (i, j) in ((1, 1), (2, 1), (1, 2), (2, 2), (0, 1))
            box((x, y, 0.03 if revealed else 0.07), (0.44, 0.44, 0.06 if revealed else 0.14), open_ if revealed else tile, 0.04)
    blue = material("one", (0.10, 0.30, 0.95), 0.4)
    box((-0.74, -0.25, 0.065), (0.075, 0.3, 0.01), blue, 0.0)
    box((-0.79, -0.13, 0.065), (0.1, 0.06, 0.01), blue, 0.0, rot=35)
    box((-0.74, -0.385, 0.065), (0.2, 0.06, 0.01), blue, 0.0)
    black = material("mine", (0.03, 0.03, 0.035), 0.18, metal=0.3, coat=1.0)
    c = Vector((0.0, 0.0, 0.3))
    sphere(tuple(c), 0.3, black)
    for k in range(8):
        a = k / 8 * math.tau
        v = Vector((math.cos(a), math.sin(a), 0.0))
        rod(c + v * 0.25, c + v * 0.42, 0.055, black, verts=24, r2=0.012)
    for v in (Vector((0, 0, 1)),):
        rod(c + v * 0.25, c + v * 0.4, 0.055, black, verts=24, r2=0.012)
    shine = material("shine", (1, 1, 1), 0.1, emit=3.0)
    sphere((c.x - 0.1, c.y + 0.1, c.z + 0.22), 0.06, shine)
    red = material("flag", (0.95, 0.10, 0.12), 0.35, coat=0.6)
    pole = material("pole", (0.12, 0.12, 0.14), 0.3, metal=0.5)
    box((0.7, 0.75, 0.15), (0.035, 0.3, 0.012), pole, 0.0)
    box((0.75, 0.6, 0.15), (0.2, 0.05, 0.012), pole, 0.0)
    bpy.ops.mesh.primitive_cone_add(vertices=3, radius1=0.13, depth=0.012, location=(0.8, 0.83, 0.158))
    flag = bpy.context.object
    flag.rotation_euler = (0, 0, math.radians(-90))
    flag.scale = (0.7, 1.0, 1.0)
    flag.data.materials.append(red)


{"calculator": calculator, "textedit": textedit, "preview": preview, "sketch": sketch, "mines": mines}[app]()

cam_data = bpy.data.cameras.new("cam")
cam_data.type = "ORTHO"
cam_data.ortho_scale = 2.05
cam = bpy.data.objects.new("cam", cam_data)
scene.collection.objects.link(cam)
tilt = math.radians(14)
cam.location = Vector((0, -10 * math.sin(tilt), 10 * math.cos(tilt)))
cam.rotation_euler = (Vector((0, 0.06, 0)) - cam.location).to_track_quat("-Z", "Y").to_euler()
scene.camera = cam


def light(name, loc, energy, size_):
    ld = bpy.data.lights.new(name, "AREA")
    ld.energy = energy
    ld.size = size_
    o = bpy.data.objects.new(name, ld)
    o.location = loc
    o.rotation_euler = (Vector((0, 0, 0)) - Vector(loc)).to_track_quat("-Z", "Y").to_euler()
    scene.collection.objects.link(o)


light("key", (-2.5, 2.5, 5), 300, 3.5)
light("fill", (3, -3, 4), 120, 5)

scene.render.filepath = out
bpy.ops.render.render(write_still=True)
