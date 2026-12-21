// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

// Hardware surface adapter for Silver. Both pipelines consume the same packed
// instances, atlas and compositor layers. No CPU pixel buffer or readback.
#include "gpu_frame.h"
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <wgpu.h>

static const char vs[] =
#include "web.vert.inc"
    ;
static const uint32_t fs[] =
#include "web.frag.inc"
    ;

typedef struct {
  WGPUInstance instance;
  WGPUSurface surface;
  WGPUAdapter adapter;
  WGPUDevice device;
  WGPUQueue queue;
  WGPURenderPipeline pipeline;
  WGPUBindGroupLayout layout;
  WGPUBindGroup group;
  WGPUBuffer buffers[5];
  size_t capacity[5];
  WGPUTexture texture, snapshot;
  WGPUTextureView scene;
  WGPUSampler sampler;
  uint32_t scene_width, scene_height;
  bool can_copy, glass;
  WGPUTextureFormat format;
  uint32_t width, height;
  AtlasCursor atlas;
  uint64_t commit;
  atomic_bool failed;
} Web;

static void error_message(WGPUStringView message) {
  fprintf(stderr, "Silver WebGPU: %.*s\n", (int)message.length,
          message.data ? message.data : "");
}
static void adapter_ready(WGPURequestAdapterStatus status, WGPUAdapter adapter,
                          WGPUStringView message, void *ctx, void *unused) {
  Web *w = ctx;
  if (status == WGPURequestAdapterStatus_Success)
    w->adapter = adapter;
  else {
    error_message(message);
    w->failed = true;
  }
}
static void device_ready(WGPURequestDeviceStatus status, WGPUDevice device,
                         WGPUStringView message, void *ctx, void *unused) {
  Web *w = ctx;
  if (status == WGPURequestDeviceStatus_Success)
    w->device = device;
  else {
    error_message(message);
    w->failed = true;
  }
}
static void invalid(WGPUDevice const *device, WGPUErrorType type,
                    WGPUStringView message, void *ctx, void *unused) {
  error_message(message);
  ((Web *)ctx)->failed = true;
}

static void web_close(void *ctx) {
  Web *w = ctx;
  if (w->texture)
    wgpuTextureRelease(w->texture);
  if (w->device)
    wgpuDevicePoll(w->device, true, NULL);
  if (w->width)
    wgpuSurfaceUnconfigure(w->surface);
  if (w->group)
    wgpuBindGroupRelease(w->group);
  for (int i = 0; i < 5; i++)
    if (w->buffers[i])
      wgpuBufferRelease(w->buffers[i]);
  if (w->scene)
    wgpuTextureViewRelease(w->scene);
  if (w->snapshot)
    wgpuTextureRelease(w->snapshot);
  if (w->sampler)
    wgpuSamplerRelease(w->sampler);
  if (w->layout)
    wgpuBindGroupLayoutRelease(w->layout);
  if (w->pipeline)
    wgpuRenderPipelineRelease(w->pipeline);
  if (w->queue)
    wgpuQueueRelease(w->queue);
  if (w->device)
    wgpuDeviceRelease(w->device);
  if (w->adapter)
    wgpuAdapterRelease(w->adapter);
  if (w->surface)
    wgpuSurfaceRelease(w->surface);
  if (w->instance)
    wgpuInstanceRelease(w->instance);
  free(w);
}

static WGPUShaderModule shader(Web *w, const uint32_t *code, size_t bytes) {
  WGPUShaderSourceSPIRV source = WGPU_SHADER_SOURCE_SPIRV_INIT;
  source.code = code;
  source.codeSize = bytes / 4;
  WGPUShaderModuleDescriptor desc = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
  desc.nextInChain = &source.chain;
  return wgpuDeviceCreateShaderModule(w->device, &desc);
}
static bool create_pipeline(Web *w) {
  WGPUBlendState blend = WGPU_BLEND_STATE_INIT;
  blend.color.srcFactor = WGPUBlendFactor_SrcAlpha;
  blend.color.dstFactor = blend.alpha.dstFactor =
      WGPUBlendFactor_OneMinusSrcAlpha;
  blend.alpha.srcFactor = WGPUBlendFactor_One;
  WGPUColorTargetState target = WGPU_COLOR_TARGET_STATE_INIT;
  target.format = w->format;
  target.blend = &blend;
  WGPUFragmentState fragment = WGPU_FRAGMENT_STATE_INIT;
  fragment.targetCount = 1;
  fragment.targets = &target;
  WGPURenderPipelineDescriptor desc = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
  desc.fragment = &fragment;
  // Explicit builtin outputs avoid translating the GLSL gl_PerVertex
  // block into a private SPIR-V variable with invalid layout decorations.
  WGPUShaderSourceWGSL source = WGPU_SHADER_SOURCE_WGSL_INIT;
  source.code = (WGPUStringView){vs, sizeof vs - 1};
  WGPUShaderModuleDescriptor vertex = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
  vertex.nextInChain = &source.chain;
  desc.vertex.module = wgpuDeviceCreateShaderModule(w->device, &vertex);
  fragment.module = shader(w, fs, sizeof fs);
  if (desc.vertex.module && fragment.module && !w->failed)
    w->pipeline = wgpuDeviceCreateRenderPipeline(w->device, &desc);
  if (desc.vertex.module)
    wgpuShaderModuleRelease(desc.vertex.module);
  if (fragment.module)
    wgpuShaderModuleRelease(fragment.module);
  if (!w->pipeline || w->failed)
    return false;
  w->layout = wgpuRenderPipelineGetBindGroupLayout(w->pipeline, 0);
  return w->layout && !w->failed;
}
static Web *open_backend(struct wl_display *display, struct wl_surface *surface,
                         WGPUInstanceBackend backends) {
  Web *w = calloc(1, sizeof *w);
  if (!w)
    return NULL;
  atomic_init(&w->failed, false);
  WGPUInstanceDescriptor instance = WGPU_INSTANCE_DESCRIPTOR_INIT;
  WGPUInstanceExtras extras = {0};
  extras.chain.sType = (WGPUSType)WGPUSType_InstanceExtras;
  extras.backends = backends;
  extras.flags = WGPUInstanceFlag_Default;
  instance.nextInChain = &extras.chain;
  w->instance = wgpuCreateInstance(&instance);
  if (!w->instance)
    goto fail;
  WGPUSurfaceSourceWaylandSurface src =
      WGPU_SURFACE_SOURCE_WAYLAND_SURFACE_INIT;
  src.display = display;
  src.surface = surface;
  WGPUSurfaceDescriptor sd = WGPU_SURFACE_DESCRIPTOR_INIT;
  sd.nextInChain = &src.chain;
  w->surface = wgpuInstanceCreateSurface(w->instance, &sd);
  if (!w->surface)
    goto fail;
  WGPURequestAdapterOptions options = WGPU_REQUEST_ADAPTER_OPTIONS_INIT;
  options.compatibleSurface = w->surface;
  WGPURequestAdapterCallbackInfo callback =
      WGPU_REQUEST_ADAPTER_CALLBACK_INFO_INIT;
  callback.mode = WGPUCallbackMode_AllowProcessEvents;
  callback.callback = adapter_ready;
  callback.userdata1 = w;
  wgpuInstanceRequestAdapter(w->instance, &options, callback);
  while (!w->adapter && !w->failed)
    wgpuInstanceProcessEvents(w->instance);
  if (!w->adapter)
    goto fail;
  WGPUAdapterInfo info = WGPU_ADAPTER_INFO_INIT;
  if (wgpuAdapterGetInfo(w->adapter, &info) != WGPUStatus_Success)
    goto fail;
  bool hardware = info.adapterType == WGPUAdapterType_DiscreteGPU ||
                  info.adapterType == WGPUAdapterType_IntegratedGPU;
  fprintf(stderr, "Silver WebGPU / %.*s / backend=%u / adapter=%u%s\n",
          (int)info.device.length, info.device.data, info.backendType,
          info.adapterType, hardware ? "" : " (rejected)");
  wgpuAdapterInfoFreeMembers(info);
  if (!hardware)
    goto fail;
  WGPUSurfaceCapabilities caps = WGPU_SURFACE_CAPABILITIES_INIT;
  if (wgpuSurfaceGetCapabilities(w->surface, w->adapter, &caps) !=
      WGPUStatus_Success)
    goto fail;
  for (size_t i = 0; i < caps.formatCount; i++) {
    WGPUTextureFormat f = caps.formats[i];
    if (f == WGPUTextureFormat_BGRA8UnormSrgb ||
        f == WGPUTextureFormat_RGBA8UnormSrgb) {
      w->format = f;
      break;
    }
  }
  w->can_copy = (caps.usages & WGPUTextureUsage_CopySrc) != 0;
  wgpuSurfaceCapabilitiesFreeMembers(caps);
  if (!w->format)
    goto fail;
  WGPUDeviceDescriptor dd = WGPU_DEVICE_DESCRIPTOR_INIT;
  dd.uncapturedErrorCallbackInfo.callback = invalid;
  dd.uncapturedErrorCallbackInfo.userdata1 = w;
  WGPURequestDeviceCallbackInfo ready = WGPU_REQUEST_DEVICE_CALLBACK_INFO_INIT;
  ready.mode = WGPUCallbackMode_AllowProcessEvents;
  ready.callback = device_ready;
  ready.userdata1 = w;
  wgpuAdapterRequestDevice(w->adapter, &dd, ready);
  while (!w->device && !w->failed)
    wgpuInstanceProcessEvents(w->instance);
  if (!w->device)
    goto fail;
  WGPUSamplerDescriptor sampler = WGPU_SAMPLER_DESCRIPTOR_INIT;
  sampler.minFilter = sampler.magFilter = WGPUFilterMode_Linear;
  w->sampler = wgpuDeviceCreateSampler(w->device, &sampler);
  if (!w->sampler)
    goto fail;
  w->queue = wgpuDeviceGetQueue(w->device);
  if (!w->queue || !create_pipeline(w))
    goto fail;
  return w;
fail:
  web_close(w);
  return NULL;
}

static void *web_open(struct wl_display *display, struct wl_surface *surface) {
  // Avoid initializing a second graphics stack on Vulkan-capable desktops.
  // Retain adapter discovery on machines without a usable Vulkan device.
  Web *w = open_backend(display, surface, WGPUInstanceBackend_Vulkan);
  return w ? w : open_backend(display, surface, WGPUInstanceBackend_All);
}

// Queue writes are ordered against previous submissions. Keep bindings stable
// until a growing span needs a larger allocation.
static bool upload(Web *w, unsigned i, const void *src, size_t size) {
  const size_t minimum[] = {144, 4, 4, 48, 16};
  if (size % 4 || (size && !src))
    return false;
  size_t bytes = size < minimum[i] ? minimum[i] : size;
  if (w->capacity[i] < bytes) {
    if (w->group) {
      wgpuBindGroupRelease(w->group);
      w->group = NULL;
    }
    if (w->buffers[i])
      wgpuBufferRelease(w->buffers[i]);
    WGPUBufferDescriptor desc = WGPU_BUFFER_DESCRIPTOR_INIT;
    desc.usage = WGPUBufferUsage_CopyDst |
                 (i == 4 ? WGPUBufferUsage_Uniform : WGPUBufferUsage_Storage);
    desc.size = bytes;
    w->buffers[i] = wgpuDeviceCreateBuffer(w->device, &desc);
    if (!w->buffers[i] || w->failed)
      return false;
    w->capacity[i] = bytes;
  }
  if (size)
    wgpuQueueWriteBuffer(w->queue, w->buffers[i], 0, src, size);
  return !w->failed;
}
// Ordinary frames bind a single dummy texel. Allocate a full snapshot
// only for a filtered scene and replace it on resize, before acquisition.
static bool prepare_scene(Web *w, const GpuFrame *frame) {
  uint32_t width = w->glass ? frame->width : 1;
  uint32_t height = w->glass ? frame->height : 1;
  if (width == w->scene_width && height == w->scene_height && w->scene)
    return true;
  if (w->group) {
    wgpuBindGroupRelease(w->group);
    w->group = NULL;
  }
  if (w->scene) {
    wgpuTextureViewRelease(w->scene);
    w->scene = NULL;
  }
  if (w->snapshot)
    wgpuTextureRelease(w->snapshot);
  WGPUTextureDescriptor desc = WGPU_TEXTURE_DESCRIPTOR_INIT;
  desc.size = (WGPUExtent3D){width, height, 1};
  desc.usage = WGPUTextureUsage_CopyDst | WGPUTextureUsage_TextureBinding;
  desc.format = w->format;
  desc.dimension = WGPUTextureDimension_2D;
  w->snapshot = wgpuDeviceCreateTexture(w->device, &desc);
  if (!w->snapshot || w->failed)
    return false;
  w->scene = wgpuTextureCreateView(w->snapshot, NULL);
  w->scene_width = width;
  w->scene_height = height;
  return w->scene && !w->failed;
}

static bool update(Web *w, const GpuFrame *frame) {
  if (!frame->commit || frame->commit != w->commit) {
    if (!upload(w, 0, frame->instances, (size_t)frame->count * 144))
      return false;
    w->glass = false;
    if (w->can_copy) {
      for (uint32_t i = 0; i < frame->count; i++) {
        if (glass_at(frame, i)) {
          w->glass = true;
          break;
        }
      }
    }
    w->commit = frame->commit;
  }
  if (!atlas_continues(w->atlas, frame)) {
    w->atlas = (AtlasCursor){0};
    if (!upload(w, 1, frame->mask, (size_t)frame->mask_w * frame->mask_h) ||
        !upload(w, 2, frame->color,
                (size_t)frame->color_w * frame->color_h * 4))
      return false;
  } else if (w->atlas.entries != frame->entries) {
    // Queue writes require word alignment. Merge adjacent shelves into one
    // contiguous write per changed plane instead of queuing each glyph row.
    size_t start[3] = {0, SIZE_MAX, SIZE_MAX}, end[3] = {0};
    for (uint32_t i = w->atlas.entries; i < frame->entries; ++i) {
      AtlasRegion r = frame->regions[i];
      if (!r.w || !r.h)
        continue;
      AtlasPatch p;
      if (!atlas_patch(frame, r, &p))
        return false;
      unsigned b = p.binding;
      size_t last = p.offset + (p.rows - 1) * p.stride + p.bytes;
      if (p.offset < start[b])
        start[b] = p.offset & ~(size_t)3;
      if (last > end[b])
        end[b] = (last + 3) & ~(size_t)3;
    }
    for (unsigned b = 1; b <= 2; ++b) {
      if (!end[b])
        continue;
      if (end[b] > w->capacity[b])
        return false;
      const uint8_t *plane = b == 1 ? frame->mask : frame->color;
      wgpuQueueWriteBuffer(w->queue, w->buffers[b], start[b], plane + start[b],
                           end[b] - start[b]);
    }
    if (w->failed)
      return false;
  }
  w->atlas = atlas_cursor(frame);
  struct {
    float width, height;
    uint32_t mask, color;
  } params = {frame->width, frame->height, frame->mask_w, frame->color_w};
  if (!upload(w, 3, frame->layers, (size_t)frame->layer_count * 48) ||
      !upload(w, 4, &params, sizeof params))
    return false;
  if (!prepare_scene(w, frame))
    return false;
  if (!w->group) {
    WGPUBindGroupEntry entries[7] = {0};
    for (int i = 0; i < 5; i++) {
      entries[i].binding = i;
      entries[i].buffer = w->buffers[i];
      entries[i].size = w->capacity[i];
    }
    WGPUBindGroupDescriptor desc = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    desc.layout = w->layout;
    entries[5].binding = 5;
    entries[5].textureView = w->scene;
    entries[6].binding = 6;
    entries[6].sampler = w->sampler;
    desc.entryCount = 7;
    desc.entries = entries;
    w->group = wgpuDeviceCreateBindGroup(w->device, &desc);
  }
  return w->group && !w->failed;
}
static bool acquire(Web *w, const GpuFrame *frame) {
  for (int attempt = 0; attempt < 2; attempt++) {
    if (attempt || w->width != frame->width || w->height != frame->height) {
      WGPUSurfaceConfiguration config = WGPU_SURFACE_CONFIGURATION_INIT;
      config.device = w->device;
      config.usage = WGPUTextureUsage_RenderAttachment |
                     (w->can_copy ? WGPUTextureUsage_CopySrc : 0);
      config.format = w->format;
      config.width = w->width = frame->width;
      config.height = w->height = frame->height;
      config.presentMode = WGPUPresentMode_Fifo;
      wgpuSurfaceConfigure(w->surface, &config);
      if (w->failed)
        return false;
    }
    WGPUSurfaceTexture surface = WGPU_SURFACE_TEXTURE_INIT;
    wgpuSurfaceGetCurrentTexture(w->surface, &surface);
    if (surface.status == WGPUSurfaceGetCurrentTextureStatus_SuccessOptimal ||
        surface.status ==
            WGPUSurfaceGetCurrentTextureStatus_SuccessSuboptimal) {
      w->texture = surface.texture;
      return w->texture != NULL;
    }
    if (surface.texture)
      wgpuTextureRelease(surface.texture);
    if (surface.status != WGPUSurfaceGetCurrentTextureStatus_Outdated &&
        surface.status != WGPUSurfaceGetCurrentTextureStatus_Timeout)
      break;
  }
  return false;
}
static bool web_draw(void *ctx, const GpuFrame *frame) {
  Web *w = ctx;
  if (w->failed || w->texture || !update(w, frame) || !acquire(w, frame))
    return false;
  WGPURenderPassColorAttachment color = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
  color.view = wgpuTextureCreateView(w->texture, NULL);
  if (!color.view)
    return false;
  color.loadOp = WGPULoadOp_Clear;
  color.storeOp = WGPUStoreOp_Store;
  color.clearValue = (WGPUColor){frame->clear[0], frame->clear[1],
                                 frame->clear[2], frame->clear[3]};
  WGPURenderPassDescriptor desc = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
  desc.colorAttachmentCount = 1;
  desc.colorAttachments = &color;
  WGPUCommandEncoder enc = wgpuDeviceCreateCommandEncoder(w->device, NULL);
  bool ok = enc != NULL;
  uint32_t first = 0;
  // Close the color pass before copying its attachment. The resumed pass
  // starts at the filtered quad and ends just before the next filter.
  for (uint32_t i = w->glass ? 0 : frame->count; ok; i++) {
    bool last = i == frame->count;
    if (!last && !glass_at(frame, i))
      continue;
    WGPURenderPassEncoder pass = wgpuCommandEncoderBeginRenderPass(enc, &desc);
    if (!pass) {
      ok = false;
      break;
    }
    if (i > first) {
      wgpuRenderPassEncoderSetPipeline(pass, w->pipeline);
      wgpuRenderPassEncoderSetBindGroup(pass, 0, w->group, 0, NULL);
      wgpuRenderPassEncoderDraw(pass, 6, i - first, 0, first);
    }
    wgpuRenderPassEncoderEnd(pass);
    wgpuRenderPassEncoderRelease(pass);
    if (last)
      break;
    WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    src.texture = w->texture;
    dst.texture = w->snapshot;
    WGPUExtent3D extent = {frame->width, frame->height, 1};
    wgpuCommandEncoderCopyTextureToTexture(enc, &src, &dst, &extent);
    first = i;
    color.loadOp = WGPULoadOp_Load;
  }
  WGPUCommandBuffer cmd = ok ? wgpuCommandEncoderFinish(enc, NULL) : NULL;
  if (enc)
    wgpuCommandEncoderRelease(enc);
  wgpuTextureViewRelease(color.view);
  if (!cmd)
    return false;
  if (!w->failed)
    wgpuQueueSubmit(w->queue, 1, &cmd);
  wgpuCommandBufferRelease(cmd);
  return !w->failed;
}
static bool web_present(void *ctx) {
  Web *w = ctx;
  WGPUStatus status = wgpuSurfacePresent(w->surface);
  wgpuTextureRelease(w->texture);
  w->texture = NULL;
  return status == WGPUStatus_Success && !w->failed;
}
const SilverWebGPU silver_webgpu_v2 = {web_open, web_draw, web_present,
                                       web_close};
