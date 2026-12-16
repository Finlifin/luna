#version 450
layout(std430,binding=1) readonly buffer Overlay { uint pixels[]; };
layout(push_constant) uniform Params {
    vec2 size, origin, extent;
    uint mode;
};
layout(location=0) flat in uint rgb;
layout(location=0) out vec4 color;
void main() {
    vec3 c;
    float a=1.0;
    if (mode==0) {
        float t=clamp((gl_FragCoord.y-origin.y)/extent.y,0.0,1.0);
        c=mix(vec3(40,41,43),vec3(97,98,101),t)/255.0;
    } else {
        uint value=rgb;
        if (mode==3) {
            value=pixels[uint(gl_FragCoord.y)*uint(size.x)+uint(gl_FragCoord.x)];
            if (value==0xff000000u) discard;
            a=1.0-float(value>>24)/255.0;
        }
        c=unpackUnorm4x8(value).bgr;
    }
    color=vec4(mix(pow((c+0.055)/1.055,vec3(2.4)), c/12.92,lessThanEqual(c,vec3(0.04045))),a);
}
