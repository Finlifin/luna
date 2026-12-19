#version 430 core
layout(std430,binding=0) readonly buffer Cells { uvec4 cells[]; };
layout(location=0) uniform ivec4 metrics;
layout(location=0) flat out uvec4 cell;
layout(location=1) out vec2 local;
const vec2 corners[6]=vec2[6](vec2(0,0),vec2(0,1),vec2(1,0),vec2(1,0),vec2(0,1),vec2(1,1));
void main() {
    int i=gl_InstanceID;
    cell=cells[i];
    vec2 size=vec2(metrics.w,metrics.w*2);
    local=corners[gl_VertexID]*size;
    if ((cell.w&16u)!=0u) local.x*=2.;
    if ((cell.w&32u)!=0u) local.x=0.;
    vec2 p=size*vec2(i%metrics.z,i/metrics.z)+local;
    gl_Position=vec4((2.*p/vec2(metrics.xy)-1.)*vec2(1,-1),0,1);
}
