#version 450
// Flurry triangles use a packed 40-byte layout shared by segments.
struct Primitive { float ax,ay,az,bx,by,bz,cx,cy,cz; uint color; };
layout(std430,binding=0) readonly buffer Faces { Primitive faces[]; };
layout(std430,binding=2) readonly buffer Lines { Primitive lines[]; };
layout(push_constant) uniform Params {
    vec2 size, origin, extent;
    uint mode;
};
layout(location=0) flat out uint rgb;
void main() {
    rgb=0;
    if (mode==0 || mode==3) {
        gl_Position=vec4(gl_VertexIndex==1?3:-1,gl_VertexIndex==2?3:-1,0,1);
        return;
    }
    bool line=mode==2;
    Primitive t=line ? lines[gl_InstanceIndex] : faces[gl_InstanceIndex];
    vec3 p=gl_VertexIndex==0 ? vec3(t.ax,t.ay,t.az) :
           gl_VertexIndex==1 ? vec3(t.bx,t.by,t.bz) : vec3(t.cx,t.cy,t.cz);
    vec2 pos=(p.xy + origin + 0.5)*2.0/size - 1.0;
    // Keep the editor's larger-Z-is-nearer convention.
    gl_Position=vec4(pos, clamp(0.5+(p.z+(line?0.025:0.0))/16384.0,0.0,1.0),1);
    rgb=t.color;
}
