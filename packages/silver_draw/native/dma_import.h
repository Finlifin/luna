// An exported VA surface may back both images with the same object. Each
// successful Vulkan import consumes its own duplicate, never the producer fd.
static void dma_clear(Gpu *g, DmaImage *d) {
  for (int i = 0; i < 2; i++) {
    vkDestroyImageView(g->device, d->view[i], NULL);
    vkDestroyImage(g->device, d->image[i], NULL);
    vkFreeMemory(g->device, d->memory[i], NULL);
  }
  if (d->frame.release)
    d->frame.release(d->frame.lease);
  *d = (DmaImage){0};
}
static bool dma_plane(Gpu *g, DmaImage *d, int i) {
  SilverDmaFrame *v = &d->frame;
  SilverPlane p = v->planes[i];
  uint32_t w = (v->width + i) >> i, h = (v->height + i) >> i;
  VkFormat fmt = v->bits == 10
                     ? (i ? VK_FORMAT_R16G16_UNORM : VK_FORMAT_R16_UNORM)
                     : (i ? VK_FORMAT_R8G8_UNORM : VK_FORMAT_R8_UNORM);
  if (p.fd < 0 || p.pitch < w * (1 + i) * (v->bits == 10 ? 2 : 1))
    return false;
  VkPhysicalDeviceImageDrmFormatModifierInfoEXT query = {
      .sType =
          VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
      .drmFormatModifier = p.modifier,
      .sharingMode = VK_SHARING_MODE_EXCLUSIVE};
  VkPhysicalDeviceExternalImageFormatInfo external = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
      .pNext = &query,
      .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
  VkPhysicalDeviceImageFormatInfo2 info = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
      .pNext = &external,
      .type = VK_IMAGE_TYPE_2D,
      .format = fmt,
      .tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
      .usage = VK_IMAGE_USAGE_SAMPLED_BIT};
  VkExternalImageFormatProperties props = {
      .sType = VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
  VkImageFormatProperties2 out = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, .pNext = &props};
  CHECK(vkGetPhysicalDeviceImageFormatProperties2(g->physical, &info, &out));
  if (!(props.externalMemoryProperties.externalMemoryFeatures &
        VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT))
    return false;
  VkSubresourceLayout layout = {.offset = p.offset, .rowPitch = p.pitch};
  VkImageDrmFormatModifierExplicitCreateInfoEXT modifier = {
      .sType =
          VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
      .drmFormatModifier = p.modifier,
      .drmFormatModifierPlaneCount = 1,
      .pPlaneLayouts = &layout};
  VkExternalMemoryImageCreateInfo ext = {
      .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
      .pNext = &modifier,
      .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
  VkImageCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                          .pNext = &ext,
                          .imageType = VK_IMAGE_TYPE_2D,
                          .format = fmt,
                          .extent = {w, h, 1},
                          .mipLevels = 1,
                          .arrayLayers = 1,
                          .samples = VK_SAMPLE_COUNT_1_BIT,
                          .tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
                          .usage = VK_IMAGE_USAGE_SAMPLED_BIT};
  CHECK(vkCreateImage(g->device, &ci, NULL, &d->image[i]));
  VkMemoryRequirements req;
  vkGetImageMemoryRequirements(g->device, d->image[i], &req);
  VkMemoryFdPropertiesKHR fdp = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR};
  CHECK(g->fd_props(g->device, VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                    p.fd, &fdp));
  uint32_t types = req.memoryTypeBits & fdp.memoryTypeBits;
  if (!types)
    return false;
  VkMemoryDedicatedAllocateInfo dedicated = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
      .image = d->image[i]};
  VkImportMemoryFdInfoKHR imp = {
      .sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
      .pNext = &dedicated,
      .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
      .fd = fcntl(p.fd, F_DUPFD_CLOEXEC, 0)};
  if (imp.fd < 0)
    return false;
  VkMemoryAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                             .pNext = &imp,
                             .allocationSize = req.size,
                             .memoryTypeIndex = __builtin_ctz(types)};
  VkResult r = vkAllocateMemory(g->device, &ai, NULL, &d->memory[i]);
  if (r != VK_SUCCESS) {
    close(imp.fd);
    CHECK(r);
  }
  CHECK(vkBindImageMemory(g->device, d->image[i], d->memory[i], 0));
  VkImageViewCreateInfo vi = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
      .image = d->image[i],
      .viewType = VK_IMAGE_VIEW_TYPE_2D,
      .format = fmt,
      .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
  CHECK(vkCreateImageView(g->device, &vi, NULL, &d->view[i]));
  return true;
}
static bool dma_update(Gpu *g, Flight *f) {
  SilverDmaFrame next = {0};
  int r = g->source->acquire(g->source->context, f->dma.frame.serial, &next);
  if (r <= 0)
    return r == 0;
  dma_clear(g, &f->dma);
  f->dma.frame = next;
  if (!next.release || !next.serial || !next.visible_w || !next.visible_h ||
      next.visible_w > next.width || next.visible_h > next.height ||
      next.width > 16384 || next.height > 16384 || !(next.aspect > 0) ||
      (next.bits != 8 && next.bits != 10) || !dma_plane(g, &f->dma, 0) ||
      !dma_plane(g, &f->dma, 1)) {
    fprintf(stderr,
            "Silver: cannot import DMA-BUF (%ux%u, %u-bit, modifier %llx)\n",
            next.width, next.height, next.bits,
            (unsigned long long)next.planes[0].modifier);
    dma_clear(g, &f->dma);
    return false;
  }
  for (int i = 0; i < 2; i++) {
    VkDescriptorImageInfo image = {g->sampler, f->dma.view[i],
                                   VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write = {
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = f->set,
        .dstBinding = 4 + i,
        .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
        .pImageInfo = &image};
    vkUpdateDescriptorSets(g->device, 1, &write, 0, NULL);
  }
  if (!g->imported++)
    fprintf(stderr, "Silver DMA-BUF: %ux%u %s modifier 0x%llx -> Vulkan\n",
            next.visible_w, next.visible_h, next.bits == 10 ? "P010" : "NV12",
            (unsigned long long)next.planes[0].modifier);
  return true;
}
static void dma_barrier(Gpu *g, Flight *f, bool acquire) {
  VkImageMemoryBarrier2 b[2];
  for (int i = 0; i < 2; i++) {
    b[i] = (VkImageMemoryBarrier2){
        .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        .image = f->dma.image[i],
        .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1},
        .srcQueueFamilyIndex =
            acquire ? VK_QUEUE_FAMILY_FOREIGN_EXT : g->family,
        .dstQueueFamilyIndex =
            acquire ? g->family : VK_QUEUE_FAMILY_FOREIGN_EXT,
        .oldLayout = acquire ? VK_IMAGE_LAYOUT_GENERAL
                             : VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        .newLayout = acquire ? VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL
                             : VK_IMAGE_LAYOUT_GENERAL,
        .srcStageMask = acquire ? 0 : VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
        .dstStageMask = acquire ? VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT : 0,
        .srcAccessMask = acquire ? 0 : VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
        .dstAccessMask = acquire ? VK_ACCESS_2_SHADER_SAMPLED_READ_BIT : 0};
  }
  VkDependencyInfo dep = {.sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                          .imageMemoryBarrierCount = 2,
                          .pImageMemoryBarriers = b};
  vkCmdPipelineBarrier2(f->cmd, &dep);
}
int sw_gpu_dma_source(Gpu *g, SilverDmaSource *source) {
  if (!g || !g->fd_props || !source || !source->acquire || g->source ||
      g->frames)
    return 0;
  g->source = source;
  return 1;
}
