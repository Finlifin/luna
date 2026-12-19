// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

// Each glass surface reads the preceding draw calls, including earlier
// glass surfaces. One device-local image is reused in graphics queue order.
static bool glass_at(const GpuFrame *frame, uint32_t i) {
  uint32_t flags;
  memcpy(&flags, (const char *)frame->instances + 144ull * i + 132,
         sizeof flags);
  return (flags & 64u) != 0;
}

static bool glass_bind(Gpu *g, Flight *f) {
  if (!g->scene.view && !make_attachment(g, &g->scene, false, true)) {
    drop_attachment(g, &g->scene);
    return false;
  }
  VkDescriptorImageInfo image = {g->sampler, g->scene.view,
                                 VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
  VkWriteDescriptorSet write = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                .dstSet = f->set,
                                .dstBinding = 6,
                                .descriptorCount = 1,
                                .descriptorType =
                                    VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                                .pImageInfo = &image};
  vkUpdateDescriptorSets(g->device, 1, &write, 0, NULL);
  return true;
}

static void glass_snapshot(Gpu *g, VkCommandBuffer cmd, VkImage image) {
  VkImageMemoryBarrier2 barriers[2] = {
      {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
       .image = image,
       .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1},
       .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
       .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
       .srcStageMask = VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
       .srcAccessMask = VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
       .dstStageMask = VK_PIPELINE_STAGE_2_COPY_BIT,
       .dstAccessMask = VK_ACCESS_2_TRANSFER_READ_BIT,
       .oldLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
       .newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL}};
  barriers[1] = barriers[0];
  barriers[1].image = g->scene.image;
  barriers[1].oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
  barriers[1].newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
  barriers[1].srcStageMask = VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT;
  barriers[1].srcAccessMask = VK_ACCESS_2_SHADER_SAMPLED_READ_BIT;
  barriers[1].dstAccessMask = VK_ACCESS_2_TRANSFER_WRITE_BIT;
  VkDependencyInfo deps = {.sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                           .imageMemoryBarrierCount = 2,
                           .pImageMemoryBarriers = barriers};
  vkCmdPipelineBarrier2(cmd, &deps);
  VkImageCopy region = {.srcSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                        .dstSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                        .extent = {g->size.width, g->size.height, 1}};
  vkCmdCopyImage(cmd, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                 g->scene.image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1,
                 &region);
  for (unsigned i = 0; i < 2; i++) {
    VkImageMemoryBarrier2 *b = barriers + i;
    b->oldLayout = b->newLayout;
    b->newLayout = i ? VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL
                     : VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
    b->dstStageMask = b->srcStageMask;
    b->srcStageMask = VK_PIPELINE_STAGE_2_COPY_BIT;
    b->srcAccessMask = b->dstAccessMask;
    b->dstAccessMask = i ? VK_ACCESS_2_SHADER_SAMPLED_READ_BIT
                         : VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT |
                               VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT;
  }
  vkCmdPipelineBarrier2(cmd, &deps);
}
