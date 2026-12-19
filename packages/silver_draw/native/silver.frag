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
layout(std430,binding=1) readonly buffer Mask { uint masks[]; };
layout(std430,binding=2) readonly buffer Color { uint colors[]; };
#ifdef SILVER_WEBGPU
layout(std140,binding=4)
#else
layout(push_constant)
#endif
uniform Push { vec2 surface; uint maskWidth; uint colorWidth;
#ifdef SILVER_VIDEO
 vec4 video;
#endif
} pc;
#ifdef SILVER_VIDEO
layout(binding=4) uniform sampler2D luma;
layout(binding=5) uniform sampler2D chroma;
vec3 sampleVideo(vec2 uv){
 vec2 end=pc.video.xy, halfTexel=0.5/vec2(textureSize(luma,0));
 vec2 coord=clamp(uv*end,halfTexel,end-halfTexel);
 vec3 yuv=vec3(texture(luma,coord).r,texture(chroma,clamp(coord,2*halfTexel,end-2*halfTexel)).rg);
 uint flags=uint(pc.video.w);
 yuv*=(flags&4u)!=0u?65535.0/256.0:255.0;
 yuv.yz-=128.0;
 yuv=(flags&2u)!=0u?yuv/((flags&4u)!=0u?255.75:255.0):(yuv-vec3(16,0,0))/vec3(219,224,224);
 vec3 rgb=(flags&1u)!=0u?
   vec3(1.5748*yuv.z,-0.187324*yuv.y-0.468124*yuv.z,1.8556*yuv.y):
   vec3(1.402*yuv.z,-0.344136*yuv.y-0.714136*yuv.z,1.772*yuv.y);
 return clamp(yuv.x+rgb,0,1);
}
#endif
#ifdef SILVER_GLASS
#ifdef SILVER_WEBGPU
layout(binding=5) uniform texture2D previousScene;
layout(binding=6) uniform sampler sceneFilter;
#define scene sampler2D(previousScene,sceneFilter)
#else
layout(binding=6) uniform sampler2D scene;
#endif
vec3 frosted(vec2 uv, float radius) {
  if(radius<=0.0) return textureLod(scene,uv,0.0).rgb;
  vec3 sum=vec3(0);
  // Stratify a Gaussian in polar coordinates with a golden angle spiral.
  float a=6.2831853*fract(52.982*fract(dot(gl_FragCoord.xy,vec2(0.06711056,0.00583715))));
  vec2 dir=vec2(cos(a),sin(a));
  for(int i=0;i<64;i++){
    float r=sqrt(-0.5*log(1.0-(float(i)+0.5)/64.0));
    sum+=textureLod(scene,uv+dir*r*radius/pc.surface,0.0).rgb;
    dir=mat2(-0.73736888,0.67549029,-0.67549029,-0.73736888)*dir;
  }
  return sum/64.0;
}
#endif
layout(location=0) flat in uint index;
layout(location=1) in vec2 local;
layout(location=0) out vec4 pixel;
float coverage(ivec2 pt,ivec2 origin,ivec2 size){
 if(any(lessThan(pt,ivec2(0)))||any(greaterThanEqual(pt,size)))return 0;
 uvec2 xy=uvec2(pt+origin);
 uint i=xy.y*pc.maskWidth+xy.x;
 return float((masks[i>>2]>>((i&3u)*8u))&255u)/255.0;
}
float grayTexel(uint i){
 return float((masks[i>>2]>>((i&3u)*8u))&255u)/255.0;
}
float graySample(uint base, uvec2 size, vec2 uv){
 vec2 pos=clamp(uv*vec2(size)-0.5,vec2(0),vec2(size)-1.0);
 uvec2 a=uvec2(pos),b=min(a+1u,size-1u);
 vec2 f=fract(pos);
 uint top=base+a.y*size.x, bottom=base+b.y*size.x;
 return mix(mix(grayTexel(top+a.x),grayTexel(top+b.x),f.x),
            mix(grayTexel(bottom+a.x),grayTexel(bottom+b.x),f.x),f.y);
}
vec3 linearize(vec3 c){
 return mix(pow((c+0.055)/1.055,vec3(2.4)),c/12.92,lessThanEqual(c,vec3(0.04045)));
}
// Filter color glyphs in premultiplied linear light, with transparent borders.
vec4 colorTexel(ivec2 pt,ivec2 origin,ivec2 size){
 if(any(lessThan(pt,ivec2(0)))||any(greaterThanEqual(pt,size)))return vec4(0);
 uvec2 xy=uvec2(origin+pt);
 vec4 c=unpackUnorm4x8(colors[xy.y*pc.colorWidth+xy.x]);
 return vec4(linearize(c.rgb)*c.a,c.a);
}
vec4 oklch(vec4 a,vec4 b,float t){
 vec4 c=mix(a,b,t);
 float h=radians(a.z+(mod(b.z-a.z+180.0,360.0)-180.0)*t);
 vec2 ab=c.y*vec2(cos(h),sin(h));
 vec3 lms=c.xxx+ab.x*vec3(0.3963377784,-0.1055613458,-0.0894841775)+ab.y*vec3(0.2158037573,-0.0638541728,-1.291485548);
 lms=lms*lms*lms;
 return vec4(mat3(4.07674166,-1.268438, -0.004196,-3.3077116,2.6097574,-0.7034186,0.2309699,-0.3413194,1.7076147)*lms,c.w);
}
void main(){
 Item s=items[index];
 vec2 p=gl_FragCoord.xy;
 if(any(lessThan(p,s.clipBox.xy))||any(greaterThanEqual(p,s.clipBox.zw)))discard;
 float opacity=1.0;
 vec2 qLocal=local;
 for(uint i=s.meta.y>>8;i!=0u;){
   Layer l=layers[i-1u];
   if(l.clipped!=0u && (any(lessThan(qLocal,l.clipBox.xy)) || any(greaterThanEqual(qLocal,l.clipBox.zw))))discard;
   opacity*=l.opacity;
   qLocal=transformPoint(l.transform,qLocal);
   i=l.parent;
 }
 if((s.meta.y>>8)!=0u)p=local;
 uint kind=s.meta.x, flags=s.meta.y&255u;
 vec4 ink=s.ink;
#ifdef SILVER_VIDEO
 vec2 uv=(p-s.box.xy)/s.box.zw-0.5;
 float ratio=(s.box.z/s.box.w)/pc.video.z;
 uv=uv*max(vec2(ratio,1.0/ratio),vec2(1))+0.5;
 if(all(greaterThanEqual(uv,vec2(0)))&&all(lessThanEqual(uv,vec2(1))))
   ink=vec4(linearize(sampleVideo(uv)),1);
#endif
 if(kind==3u){
   ivec2 at=ivec2(s.meta.z>>16,s.meta.z&65535u), size=ivec2(s.meta.w>>16,s.meta.w&65535u);
   vec2 delta=p-s.box.xy-0.5;
   ivec2 pos=ivec2(floor(delta));
   if((flags&32u)!=0u){
     vec2 f=fract(delta);
     vec4 upper=mix(colorTexel(pos,at,size),colorTexel(pos+ivec2(1,0),at,size),f.x);
     vec4 lower=mix(colorTexel(pos+ivec2(0,1),at,size),colorTexel(pos+ivec2(1,1),at,size),f.x);
     vec4 c=mix(upper,lower,f.y);
     if(c.a<=0.0)discard;
     pixel=vec4(c.rgb/c.a,c.a*opacity);
   }else{
     vec2 f=fract(delta);
     float upper=mix(coverage(pos,at,size),coverage(pos+ivec2(1,0),at,size),f.x);
     float lower=mix(coverage(pos+ivec2(0,1),at,size),coverage(pos+ivec2(1,1),at,size),f.x);
     float mask=mix(upper,lower,f.y);
     pixel=vec4(ink.rgb,ink.a*mask*opacity);
   }
   return;
 }
 float d;
 if(kind==4u){
   vec2 a=s.points.xy,b=s.radii.xy,c=s.points.zw,prev=a;
   // A midpoint control gives an exact straight segment, including dots.
   if(all(equal(b,(a+c)*0.5)) ||
      (a.x==c.x && b.x==a.x && b.y>=min(a.y,c.y) && b.y<=max(a.y,c.y)) ||
      (a.y==c.y && b.y==a.y && b.x>=min(a.x,c.x) && b.x<=max(a.x,c.x))){
     vec2 v=c-a;
     d=length(p-a-v*clamp(dot(p-a,v)/max(dot(v,v),1e-8),0,1));
   }else{
     d=1e30;
     for(int i=1;i<=24;i++){
       float t=float(i)/24.0;
       vec2 next=mix(mix(a,b,t),mix(b,c,t),t),v=next-prev;
       d=min(d,length(p-prev-v*clamp(dot(p-prev,v)/max(dot(v,v),1e-8),0,1)));
       prev=next;
     }
   }
   d-=s.params.w*0.5;
 }else{
   vec2 halfSize=s.box.zw*0.5;
   vec2 delta=p-s.box.xy-halfSize;
   if(kind==2u)halfSize+=s.params.z;
   float r=delta.y<0?(delta.x<0?s.radii.x:s.radii.y):(delta.x<0?s.radii.w:s.radii.z);
   r=clamp(r,0.0,max(0.0,min(halfSize.x,halfSize.y)));
   vec2 q=abs(delta)-halfSize+r, u=max(q,vec2(0));
   d=(kind==1u&&r>0?sqrt(length(u*u)):length(u))+min(max(q.x,q.y),0)-r;
 }
 float alpha=clamp(0.5-d,0,1);
 if(kind==2u&&s.params.y>0.5)alpha=1.0/(1.0+exp(clamp(1.65*d/(s.params.y*0.45),-20,20)));
 if(alpha<=0.0)discard;
 if(kind==6u){
    vec2 halfSize=s.box.zw*0.5;
    float edge=clamp(1.0+d/max(min(halfSize.x,halfSize.y)*0.25,1.0),0.0,1.0);
    vec2 delta=p-s.box.xy;
    vec2 shift=(delta-halfSize)/halfSize*(edge*edge*s.params.y);
    vec2 uv=s.points.xy+s.points.zw*((delta-shift)/s.box.zw);
    uvec2 size=uvec2(s.params.zw);
    float l=graySample(s.meta.z,size,uv);
    if(s.params.x>0.0){
      uint next=s.meta.z+size.x*size.y;
      l=mix(l,graySample(next,(size+1u)/2u,uv),s.params.x);
    }
    ink=vec4(linearize(mix(s.ink.rgb,s.endInk.rgb,l)),1.0);
 }
 if((flags&128u)!=0u){
    vec2 uvMesh=clamp((p-s.box.xy)/s.box.zw,0.0,1.0);
    float u=uvMesh.x,v=uvMesh.y;
    vec3 end=linearize(unpackUnorm4x8(s.meta.z).bgr);
    vec3 c=mix(mix(s.ink.rgb,s.endInk.rgb,u),mix(s.points.rgb,end,u),v*v);
    if((s.meta.w&0x80000000u)!=0u){
      float dx=(u-0.5)*2.0,k=(1.0-dx*dx)*v*v*v;
      c=mix(c,linearize(unpackUnorm4x8(s.meta.w).bgr),k*k);
    }
    // Match MeshGradient.sample_edge, including the local integer noise seed.
    if(s.points.w>0.0 || s.ink.a>0.0){
      float cell=float(1u+(s.meta.z>>30)+4u*((s.meta.w>>30)&1u));
      uvec2 xy=uvec2(max(p-s.box.xy,vec2(0.0))/cell);
      uint key=xy.x*0x9E3779B1u+xy.y*0x85EBCA77u;
      uint bits=(key^(key>>16))*0xC2B2AE3Du;
      float n=float(bits>>8)/16777216.0,n2=n*n;
      c+=(c+0.02)*(n-0.5)*clamp(s.points.w,0.0,1.0);
      c=mix(c,vec3(1.0),n2*n2*n2*clamp(s.ink.a,0.0,1.0));
    }
    if(s.endInk.a>0.0){
      float width=float(max(1u,(s.meta.z>>24)&63u));
      float tail=float((s.meta.w>>24)&63u)*0.02;
      float inset=max(-d,0.0)*(1760.0/width)/min(s.box.z,s.box.w);
      float light=(1.0-tail)/(1.0+inset*inset)+tail/(1.0+0.05*inset*inset);
      c=mix(c,linearize(unpackUnorm4x8(uint(s.params.w)).bgr),light*clamp(s.endInk.a,0.0,1.0));
    }
    ink=vec4(c,1.0);
 }
 if((flags&6u)!=0u){
    vec2 axis=s.points.zw-s.points.xy;
    float t=clamp(dot(p-s.points.xy,axis)/max(dot(axis,axis),1e-8),0,1);
    ink=(flags&4u)!=0u?oklch(s.ink,s.endInk,t):mix(s.ink,s.endInk,t);
 }
 if((flags&1u)!=0u)ink=mix(s.border,ink,clamp(0.5-d-s.params.x,0,1)/alpha);
#ifdef SILVER_GLASS
 if((flags&64u)!=0u && all(equal(textureSize(scene,0),ivec2(pc.surface)))){
 vec2 halfSize=max(s.box.zw*0.5,vec2(0.5));
 float edge=clamp(1.0+d/max(min(halfSize.x,halfSize.y)*0.25,1.0),0.0,1.0);
 vec2 shift=(p-s.box.xy-halfSize)/halfSize*(edge*edge*s.params.z);
 vec3 bg=frosted((gl_FragCoord.xy-shift)/pc.surface,s.params.y);
 ink=vec4(mix(bg,ink.rgb,ink.a),1.0);
 }
#endif
 pixel=vec4(ink.rgb,ink.a*alpha*opacity);
}
