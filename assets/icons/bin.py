import math
import random
import sys

import bpy
from mathutils import Vector

out = sys.argv[sys.argv.index("--") + 1]
full = "--full" in sys.argv
size = 256

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
try:
    scene.render.engine = "CYCLES"
    scene.cycles.samples = 96
    scene.cycles.use_denoising = True
    scene.cycles.device = "CPU"
except (TypeError, AttributeError):
    pass
scene.render.resolution_x = size
scene.render.resolution_y = size
scene.render.film_transparent = True
scene.render.image_settings.file_format = "PNG"
scene.render.image_settings.color_mode = "RGBA"
for vt in ("AgX", "Filmic", "Standard"):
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
bg.inputs[1].default_value = 0.35


def material(name, color, rough, metal=0.0, coat=0.0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    p = next(n for n in m.node_tree.nodes if n.type == "BSDF_PRINCIPLED")
    p.inputs["Base Color"].default_value = color
    p.inputs["Roughness"].default_value = rough
    p.inputs["Metallic"].default_value = metal
    for key in ("Coat Weight", "Clearcoat"):
        if key in p.inputs:
            p.inputs[key].default_value = coat
    return m


shell = material("shell", (0.50, 0.54, 0.60, 1), 0.3, 0.0, 0.5)
inner = material("inner", (0.07, 0.08, 0.10, 1), 0.7)
rim = material("rim", (0.72, 0.75, 0.80, 1), 0.2, 0.0, 0.7)
paper = material("paper", (0.93, 0.92, 0.88, 1), 0.8)

h = 1.2
bpy.ops.mesh.primitive_cone_add(vertices=96, radius1=0.40, radius2=0.50, depth=h, end_fill_type="NOTHING", location=(0, 0, h / 2))
body = bpy.context.object
body.data.materials.append(shell)
solid = body.modifiers.new("solid", "SOLIDIFY")
solid.thickness = 0.03
solid.offset = -1
solid.material_offset = 1
body.data.materials.append(inner)
bpy.ops.object.shade_smooth()

bpy.ops.mesh.primitive_cylinder_add(vertices=96, radius=0.398, depth=0.03, location=(0, 0, 0.015))
floor = bpy.context.object
floor.data.materials.append(inner)

slots = []
for i in range(28):
    a = i / 28 * math.tau
    r = 0.47
    bpy.ops.mesh.primitive_cube_add(size=1, location=(math.cos(a) * r, math.sin(a) * r, h * 0.52))
    c = bpy.context.object
    c.scale = (0.12, 0.024, h * 0.62)
    c.rotation_euler = (0, 0, a)
    c.rotation_euler.rotate_axis("Y", math.atan2(0.10, h))
    slots.append(c)
for c in slots[1:]:
    c.select_set(True)
slots[0].select_set(True)
bpy.context.view_layer.objects.active = slots[0]
bpy.ops.object.join()
cutter = bpy.context.object
cutter.hide_render = True
cut = body.modifiers.new("slots", "BOOLEAN")
cut.object = cutter
cut.operation = "DIFFERENCE"
cut.solver = "EXACT"

bpy.ops.mesh.primitive_torus_add(major_radius=0.50, minor_radius=0.035, major_segments=96, minor_segments=24, location=(0, 0, h))
ring = bpy.context.object
ring.data.materials.append(rim)
bpy.ops.object.shade_smooth()
bpy.ops.mesh.primitive_torus_add(major_radius=0.405, minor_radius=0.022, major_segments=96, minor_segments=16, location=(0, 0, 0.03))
foot = bpy.context.object
foot.data.materials.append(rim)
bpy.ops.object.shade_smooth()

if full:
    random.seed(7)
    tex = bpy.data.textures.new("crumple", "CLOUDS")
    tex.noise_scale = 0.22
    spots = [(-0.17, 0.05, h + 0.02, 0.21), (0.16, -0.06, h + 0.05, 0.23), (0.02, 0.16, h - 0.02, 0.2), (-0.02, -0.18, h + 0.0, 0.19), (0.0, 0.0, h + 0.16, 0.2), (0.22, 0.16, h - 0.05, 0.17), (-0.23, -0.15, h - 0.04, 0.17)]
    for x, y, z, r in spots:
        bpy.ops.mesh.primitive_ico_sphere_add(subdivisions=2, radius=r, location=(x, y, z))
        b = bpy.context.object
        d = b.modifiers.new("crumple", "DISPLACE")
        d.texture = tex
        d.strength = 0.16
        d.mid_level = 0.5
        d.texture_coords = "LOCAL"
        b.rotation_euler = (random.uniform(0, 3), random.uniform(0, 3), random.uniform(0, 3))
        b.data.materials.append(paper)

cam_data = bpy.data.cameras.new("cam")
cam_data.lens = 100
cam = bpy.data.objects.new("cam", cam_data)
scene.collection.objects.link(cam)
cam.location = Vector((0, -5.6, 2.9))
target = Vector((0, 0, 0.64 + (0.06 if full else 0)))
cam.rotation_euler = (target - cam.location).to_track_quat("-Z", "Y").to_euler()
scene.camera = cam


def light(name, loc, energy, size_):
    ld = bpy.data.lights.new(name, "AREA")
    ld.energy = energy
    ld.size = size_
    o = bpy.data.objects.new(name, ld)
    o.location = loc
    o.rotation_euler = (Vector((0, 0, 0.6)) - Vector(loc)).to_track_quat("-Z", "Y").to_euler()
    scene.collection.objects.link(o)


light("key", (-3, -3, 5), 260, 3)
light("fill", (4, -2, 2), 90, 4)
light("rimlight", (0, 4, 4), 160, 2)

scene.render.filepath = out
bpy.ops.render.render(write_still=True)
