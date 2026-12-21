#version 430 core
layout(binding=0) uniform sampler2D atlas;
layout(location=0) uniform ivec4 metrics;
layout(location=0) flat in uvec4 cell;
layout(location=1) in vec2 local;
layout(location=0) out vec4 outColor;
vec3 rgb(uint v){return vec3(v>>16u&255u,v>>8u&255u,v&255u)/255.;}
float mask(uint slot,ivec2 p){
    int tile=metrics.w*2;
    if (slot==0u || p.x<0 || p.x>=tile) return 0.;
    return texelFetch(atlas,ivec2(slot%64u,slot/64u)*tile+p,0).r;
}
void main(){
    ivec2 p=ivec2(local);
    uint f=cell.w;
    if((f&8u)!=0u) p.x+=int((local.y-float(metrics.w))*.17);
    uint base=cell.x&65535u;
    float a=max(mask(base,p),mask(cell.x>>16u,p));
    if((f&1u)!=0u) a=max(a,mask(base,p-ivec2(1,0))*.8);
    if((f&2u)!=0u && p.y==metrics.w*2-2) a=1.;
    if((f&4u)!=0u && p.y==metrics.w) a=1.;
    if((f&64u)!=0u && local.x<max(2.,float(metrics.w)*.12)) a=1.;
    outColor=vec4(mix(rgb(cell.z),rgb(cell.y),a),1);
}
