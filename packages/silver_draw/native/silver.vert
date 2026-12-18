#version 450
struct Item {
 vec4 box, radii, ink, endInk, border, clipBox, points, params;
 uvec4 meta;
};
struct Layer {
 vec4 transform, clipBox;
 float opacity;
 uint parent, clipped, reserved;
};
layout(std430,binding=3) readonly buffer Layers { Layer layers[]; };
vec2 transformPoint(vec4 m, vec2 p) {
 return mat2(m.x,m.y,-m.y,m.x)*p+m.zw;
}
layout(std430,binding=0) readonly buffer Items { Item items[]; };
layout(push_constant) uniform Push { vec2 surface; uint maskWidth; uint colorWidth; } pc;
layout(location=0) flat out uint index;
layout(location=1) out vec2 local;
const vec2 uv[6]=vec2[6](vec2(0,0),vec2(1,0),vec2(0,1),vec2(0,1),vec2(1,0),vec2(1,1));
void main() {
 index=gl_InstanceIndex;
 Item item=items[index];
 float pad=item.meta.x==2u ? item.params.y*2.2+abs(item.params.z)+2.0 : 1.0;
 vec2 xy=item.box.xy-vec2(pad)+uv[gl_VertexIndex]*(item.box.zw+vec2(2.0*pad));
 // Static quads use gl_FragCoord for distance. Trim rasterization to a
 // conservative integer clip while keeping the exact fragment test.
 if(item.meta.x<=1u && (item.meta.y>>8)==0u)
   xy=clamp(xy,floor(item.clipBox.xy),ceil(item.clipBox.zw));
 local=xy;
 for(uint i=item.meta.y>>8;i!=0u;){
   Layer l=layers[i-1u];
   xy=transformPoint(l.transform,xy);
   i=l.parent;
 }
 gl_Position=vec4(2.0*xy/pc.surface-1.0,0,1);
}
