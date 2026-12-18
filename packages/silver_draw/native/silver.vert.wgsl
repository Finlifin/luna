// The same 144-byte item and 48-byte layer as silver.frag.
struct Item {
  box: vec4f, radii: vec4f, ink: vec4f, endInk: vec4f,
  border: vec4f, clipBox: vec4f, points: vec4f, params: vec4f,
  flags: vec4u,
}
struct Layer {
  transform: vec4f, clipBox: vec4f, opacity: f32,
  parent: u32, clipped: u32, padding: u32,
}
struct Frame { surface: vec2f, maskWidth: u32, colorWidth: u32 }
@group(0) @binding(0) var<storage, read> items: array<Item>;
@group(0) @binding(3) var<storage, read> layers: array<Layer>;
@group(0) @binding(4) var<uniform> frame: Frame;

struct Vertex {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) index: u32,
  @location(1) local: vec2f,
}

@vertex fn main(@builtin(vertex_index) vertex: u32,
                @builtin(instance_index) index: u32) -> Vertex {
  let uv = vec2f(f32(vertex == 1u || vertex >= 4u),
                 f32(vertex == 2u || vertex == 3u || vertex == 5u));
  let item = items[index];
  let pad = select(1.0, item.params.y * 2.2 + abs(item.params.z) + 2.0,
                   item.flags.x == 2u);
  let local = item.box.xy - vec2f(pad) + uv * (item.box.zw + vec2f(2.0 * pad));
  var xy = local;
  var i = item.flags.y >> 8u;
  if item.flags.x <= 1u && i == 0u {
    xy = clamp(xy, floor(item.clipBox.xy), ceil(item.clipBox.zw));
  }
  while i != 0u {
    let layer = layers[i - 1u];
    let m = layer.transform;
    xy = mat2x2f(m.xy, vec2f(-m.y, m.x)) * xy + m.zw;
    i = layer.parent;
  }
  let clip = (2.0 * xy / frame.surface - vec2f(1.0)) * vec2f(1, -1);
  return Vertex(vec4f(clip, 0, 1), index, local);
}
