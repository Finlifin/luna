// Direct rendering into the Silver swapchain. UI generations are retained
// independently by each fence-protected flight. Damage is relative to the
// generation's immutable base, not just the preceding frame.
typedef struct {
  const void *faces, *lines;
  const uint32_t *pixels;
  uint64_t generation;
  uint32_t count, segments, left, top, width, height, wire;
  uint32_t x, y, w, h;
} ViewportFrame;
static const uint32_t viewport_vertex[] =
#include "viewport.vert.inc"
    ;
static const uint32_t viewport_fragment[] =
#include "viewport.frag.inc"
    ;

static bool viewport_init(Gpu *g) {
  if (g->viewport[4])
    return true;
  VkPhysicalDeviceProperties props;
  vkGetPhysicalDeviceProperties(g->physical, &props);
  if (!(props.limits.framebufferColorSampleCounts &
        props.limits.framebufferDepthSampleCounts & VK_SAMPLE_COUNT_8_BIT))
    return false;
  VkPipelineShaderStageCreateInfo stages[2] = {0};
  bool ok = true;
  for (int i = 0; i < 2; i++) {
    VkShaderModuleCreateInfo m = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = i ? sizeof viewport_fragment : sizeof viewport_vertex,
        .pCode = i ? viewport_fragment : viewport_vertex};
    stages[i] = (VkPipelineShaderStageCreateInfo){
        .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
        .stage = i ? VK_SHADER_STAGE_FRAGMENT_BIT : VK_SHADER_STAGE_VERTEX_BIT,
        .pName = "main"};
    if (vkCreateShaderModule(g->device, &m, NULL, &stages[i].module) !=
        VK_SUCCESS) {
      ok = false;
      break;
    }
  }
  for (int i = 0; ok && i < 5; i++)
    ok = make_pipeline(g, stages, i, &g->viewport[i]);
  for (int i = 0; i < 2; i++)
    vkDestroyShaderModule(g->device, stages[i].module, NULL);
  if (!ok)
    for (int i = 0; i < 5; i++) {
      vkDestroyPipeline(g->device, g->viewport[i], NULL);
      g->viewport[i] = VK_NULL_HANDLE;
    }
  return ok;
}
static bool make_attachment(Gpu *g, Attachment *a, bool depth, bool snapshot) {
  VkImageCreateInfo info = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
      .imageType = VK_IMAGE_TYPE_2D,
      .format = depth ? VK_FORMAT_D32_SFLOAT : g->format,
      .extent = {g->size.width, g->size.height, 1},
      .mipLevels = 1,
      .arrayLayers = 1,
      .samples = VK_SAMPLE_COUNT_8_BIT,
      .usage = VK_IMAGE_USAGE_TRANSIENT_ATTACHMENT_BIT |
               (depth ? VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT
                      : VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT)};
  if (snapshot) {
    info.samples = VK_SAMPLE_COUNT_1_BIT;
    info.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
  }
  CHECK(vkCreateImage(g->device, &info, NULL, &a->image));
  VkMemoryRequirements req;
  vkGetImageMemoryRequirements(g->device, a->image, &req);
  uint32_t i = 0;
  for (; i < g->memory.memoryTypeCount; i++)
    if ((req.memoryTypeBits & (1u << i)) &&
        (g->memory.memoryTypes[i].propertyFlags &
         VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT))
      break;
  if (i == g->memory.memoryTypeCount)
    return false;
  VkMemoryAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                .allocationSize = req.size,
                                .memoryTypeIndex = i};
  CHECK(vkAllocateMemory(g->device, &alloc, NULL, &a->memory));
  CHECK(vkBindImageMemory(g->device, a->image, a->memory, 0));
  VkImageViewCreateInfo view = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
      .image = a->image,
      .viewType = VK_IMAGE_VIEW_TYPE_2D,
      .format = info.format,
      .subresourceRange = {depth ? VK_IMAGE_ASPECT_DEPTH_BIT
                                 : VK_IMAGE_ASPECT_COLOR_BIT,
                           0, 1, 0, 1}};
  CHECK(vkCreateImageView(g->device, &view, NULL, &a->view));
  return true;
}
static bool viewport_targets(Gpu *g) {
  if (g->color.view && g->depth.view)
    return true;
  if (make_attachment(g, &g->color, false, false) &&
      make_attachment(g, &g->depth, true, false))
    return true;
  drop_attachment(g, &g->color);
  drop_attachment(g, &g->depth);
  return false;
}
static bool viewport_upload(Gpu *g, Flight *f, const ViewportFrame *v) {
  uint32_t w = g->size.width, h = g->size.height;
  if (v->x > w || v->y > h || v->w > w - v->x || v->h > h - v->y ||
      v->left > w || v->top > h || v->width > w - v->left ||
      v->height > h - v->top || !v->pixels || (v->count && !v->faces) ||
      (v->segments && !v->lines))
    return false;
  if (!upload(g, f, 0, v->faces, 40ull * v->count) ||
      !upload(g, f, 2, v->lines, 40ull * v->segments))
    return false;
  if (!v->generation || v->generation != f->overlay ||
      f->data[1].size < 4ull * w * h) {
    if (!upload(g, f, 1, v->pixels, 4ull * w * h))
      return false;
    f->overlay = v->generation;
  } else {
    for (uint32_t j = 0; j < v->h; j++) {
      size_t n = (size_t)(j + v->y) * w + v->x;
      memcpy((uint32_t *)f->data[1].map + n, v->pixels + n, 4ull * v->w);
    }
  }
  return true;
}
static void viewport_record(Gpu *g, Flight *f, Target *target,
                            const ViewportFrame *v) {
  VkCommandBuffer cmd = f->cmd;
  // Shared transient attachments are discarded and reused in queue order.
  VkImageMemoryBarrier2 barriers[2];
  for (int i = 0; i < 2; i++) {
    VkPipelineStageFlags2 stage =
        i ? (VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT |
             VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT)
          : VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
    VkAccessFlags2 access = i ? (VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT |
                                 VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT)
                              : (VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT |
                                 VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT);
    barriers[i] = (VkImageMemoryBarrier2){
        .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        .srcStageMask = stage,
        .srcAccessMask = access,
        .dstStageMask = stage,
        .dstAccessMask = access,
        .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
        .newLayout = VK_IMAGE_LAYOUT_ATTACHMENT_OPTIMAL,
        .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .image = i ? g->depth.image : g->color.image,
        .subresourceRange = {i ? VK_IMAGE_ASPECT_DEPTH_BIT
                               : VK_IMAGE_ASPECT_COLOR_BIT,
                             0, 1, 0, 1}};
  }
  VkDependencyInfo deps = {.sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                           .imageMemoryBarrierCount = 2,
                           .pImageMemoryBarriers = barriers};
  vkCmdPipelineBarrier2(cmd, &deps);
  VkRenderingAttachmentInfo color = {
      .sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
      .imageView = g->color.view,
      .imageLayout = VK_IMAGE_LAYOUT_ATTACHMENT_OPTIMAL,
      .loadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
      .storeOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
      .resolveMode = VK_RESOLVE_MODE_AVERAGE_BIT,
      .resolveImageView = target->view,
      .resolveImageLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
  VkRenderingAttachmentInfo depth = {
      .sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
      .imageView = g->depth.view,
      .imageLayout = VK_IMAGE_LAYOUT_ATTACHMENT_OPTIMAL,
      .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
      .storeOp = VK_ATTACHMENT_STORE_OP_DONT_CARE};
  VkRect2D area = {{0, 0}, g->size},
           clip = {{v->left, v->top}, {v->width, v->height}};
  VkRenderingInfo rendering = {.sType = VK_STRUCTURE_TYPE_RENDERING_INFO,
                               .renderArea = area,
                               .layerCount = 1,
                               .colorAttachmentCount = 1,
                               .pColorAttachments = &color,
                               .pDepthAttachment = &depth};
  vkCmdBeginRendering(cmd, &rendering);
  VkViewport vp = {0, 0, g->size.width, g->size.height, 0, 1};
  vkCmdSetViewport(cmd, 0, 1, &vp);
  vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, g->layout, 0, 1,
                          &f->set, 0, NULL);
  for (uint32_t mode = 0; mode < 4; mode++) {
    struct {
      float width, height, x, y, w, h;
      uint32_t mode;
    } push = {vp.width, vp.height, v->left, v->top, v->width, v->height, mode};
    vkCmdSetScissor(cmd, 0, 1, mode == 3 ? &area : &clip);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS,
                      g->viewport[mode == 1 && v->wire ? 4 : mode]);
    vkCmdPushConstants(cmd, g->layout,
                       VK_SHADER_STAGE_VERTEX_BIT |
                           VK_SHADER_STAGE_FRAGMENT_BIT,
                       0, sizeof push, &push);
    vkCmdDraw(cmd, mode == 2 ? 2 : 3,
              mode == 1   ? v->count
              : mode == 2 ? v->segments
                          : 1,
              0, 0);
  }
  vkCmdEndRendering(cmd);
}
