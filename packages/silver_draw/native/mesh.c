// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

// Synchronous offscreen queue for Silver's Flurry mesh batches. No window
// or surface is needed. The host retains all input and output spans.
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

static const uint32_t code[] =
#include "mesh.inc"
    ;
typedef struct {
  VkBuffer buffer;
  VkDeviceMemory memory;
  void *mapped;
  size_t capacity;
} Storage;
typedef struct {
  VkInstance instance;
  VkPhysicalDevice physical;
  VkPhysicalDeviceProperties props;
  VkDevice device;
  VkQueue queue;
  VkCommandPool pool;
  VkCommandBuffer cmd;
  VkDescriptorSetLayout bindings;
  VkDescriptorPool descriptors;
  VkDescriptorSet set;
  VkPipelineLayout layout;
  VkShaderModule shader;
  VkPipeline pipeline;
  VkFence fence;
  Storage buffers[4];
} Context;

#define TRY(expr)                                                              \
  do {                                                                         \
    VkResult r = (expr);                                                       \
    if (r != VK_SUCCESS) {                                                     \
      fprintf(stderr, "Silver mesh: %s failed (%d)\n", #expr, r);              \
      return false;                                                            \
    }                                                                          \
  } while (0)

static void release(Context *c, Storage *s) {
  if (s->mapped)
    vkUnmapMemory(c->device, s->memory);
  vkDestroyBuffer(c->device, s->buffer, NULL);
  vkFreeMemory(c->device, s->memory, NULL);
  *s = (Storage){0};
}
void mesh_close(Context *c) {
  if (!c)
    return;
  VkDevice d = c->device;
  if (d) {
    vkDeviceWaitIdle(d);
    vkDestroyFence(d, c->fence, NULL);
    vkDestroyCommandPool(d, c->pool, NULL);
    vkDestroyPipeline(d, c->pipeline, NULL);
    vkDestroyShaderModule(d, c->shader, NULL);
    vkDestroyPipelineLayout(d, c->layout, NULL);
    vkDestroyDescriptorPool(d, c->descriptors, NULL);
    vkDestroyDescriptorSetLayout(d, c->bindings, NULL);
    for (int i = 0; i < 4; i++)
      release(c, &c->buffers[i]);
    vkDestroyDevice(d, NULL);
  }
  if (c->instance)
    vkDestroyInstance(c->instance, NULL);
  free(c);
}

static bool initialize(Context *c) {
  VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                           .pApplicationName = "Silver Mesh",
                           .apiVersion = VK_API_VERSION_1_1};
  VkInstanceCreateInfo instance = {.sType =
                                       VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                                   .pApplicationInfo = &app};
  if (vkCreateInstance(&instance, NULL, &c->instance) != VK_SUCCESS)
    return false;
  uint32_t count = 0;
  if (vkEnumeratePhysicalDevices(c->instance, &count, NULL) != VK_SUCCESS ||
      !count)
    return false;
  VkPhysicalDevice *devices = calloc(count, sizeof(*devices));
  if (!devices)
    return false;
  uint32_t family = 0;
  int best = 0;
  if (vkEnumeratePhysicalDevices(c->instance, &count, devices) == VK_SUCCESS) {
    for (uint32_t i = 0; i < count; i++) {
      VkPhysicalDeviceProperties p;
      vkGetPhysicalDeviceProperties(devices[i], &p);
      int rank = p.deviceType == VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU     ? 2
                 : p.deviceType == VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU ? 1
                                                                          : 0;
      if (rank <= best || p.apiVersion < VK_API_VERSION_1_1)
        continue;
      uint32_t n = 0;
      vkGetPhysicalDeviceQueueFamilyProperties(devices[i], &n, NULL);
      VkQueueFamilyProperties *q = calloc(n, sizeof(*q));
      if (!q)
        continue;
      vkGetPhysicalDeviceQueueFamilyProperties(devices[i], &n, q);
      for (uint32_t j = 0; j < n; j++)
        if (q[j].queueFlags & VK_QUEUE_COMPUTE_BIT) {
          c->physical = devices[i];
          c->props = p;
          family = j;
          best = rank;
          break;
        }
      free(q);
    }
  }
  free(devices);
  if (!best)
    return false;
  float priority = 1;
  VkDeviceQueueCreateInfo qi = {.sType =
                                    VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                .queueFamilyIndex = family,
                                .queueCount = 1,
                                .pQueuePriorities = &priority};
  VkDeviceCreateInfo di = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                           .queueCreateInfoCount = 1,
                           .pQueueCreateInfos = &qi};
  TRY(vkCreateDevice(c->physical, &di, NULL, &c->device));
  VkDevice d = c->device;
  vkGetDeviceQueue(d, family, 0, &c->queue);
  VkCommandPoolCreateInfo pi = {.sType =
                                    VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                .queueFamilyIndex = family};
  TRY(vkCreateCommandPool(d, &pi, NULL, &c->pool));
  VkCommandBufferAllocateInfo ai = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = c->pool,
      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
      .commandBufferCount = 1};
  TRY(vkAllocateCommandBuffers(d, &ai, &c->cmd));
  VkFenceCreateInfo fi = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
  TRY(vkCreateFence(d, &fi, NULL, &c->fence));
  VkDescriptorSetLayoutBinding b[4];
  for (unsigned i = 0; i < 4; i++)
    b[i] = (VkDescriptorSetLayoutBinding){i, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                                          1, VK_SHADER_STAGE_COMPUTE_BIT, NULL};
  VkDescriptorSetLayoutCreateInfo bi = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
      .bindingCount = 4,
      .pBindings = b};
  TRY(vkCreateDescriptorSetLayout(d, &bi, NULL, &c->bindings));
  VkDescriptorPoolSize size = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 4};
  VkDescriptorPoolCreateInfo pool = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets = 1,
      .poolSizeCount = 1,
      .pPoolSizes = &size};
  TRY(vkCreateDescriptorPool(d, &pool, NULL, &c->descriptors));
  VkDescriptorSetAllocateInfo set = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .descriptorPool = c->descriptors,
      .descriptorSetCount = 1,
      .pSetLayouts = &c->bindings};
  TRY(vkAllocateDescriptorSets(d, &set, &c->set));
  VkPushConstantRange range = {VK_SHADER_STAGE_COMPUTE_BIT, 0, 8};
  VkPipelineLayoutCreateInfo layout = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .setLayoutCount = 1,
      .pSetLayouts = &c->bindings,
      .pushConstantRangeCount = 1,
      .pPushConstantRanges = &range};
  TRY(vkCreatePipelineLayout(d, &layout, NULL, &c->layout));
  VkShaderModuleCreateInfo shader = {
      .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize = sizeof(code),
      .pCode = code};
  TRY(vkCreateShaderModule(d, &shader, NULL, &c->shader));
  VkComputePipelineCreateInfo pipeline = {
      .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
      .layout = c->layout,
      .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                .stage = VK_SHADER_STAGE_COMPUTE_BIT,
                .module = c->shader,
                .pName = "main"}};
  TRY(vkCreateComputePipelines(d, VK_NULL_HANDLE, 1, &pipeline, NULL,
                               &c->pipeline));
  return true;
}

Context *mesh_open(void) {
  Context *c = calloc(1, sizeof(*c));
  if (!c || !initialize(c)) {
    mesh_close(c);
    return NULL;
  }
  fprintf(stderr, "Silver mesh: Vulkan 8x on %s\n", c->props.deviceName);
  return c;
}

static bool storage(Context *c, Storage *s, size_t n, bool output) {
  if (!n || n > c->props.limits.maxStorageBufferRange)
    return false;
  if (s->capacity >= n)
    return true;
  release(c, s);
  VkBufferCreateInfo info = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                             .size = n,
                             .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                             .sharingMode = VK_SHARING_MODE_EXCLUSIVE};
  TRY(vkCreateBuffer(c->device, &info, NULL, &s->buffer));
  VkMemoryRequirements req;
  vkGetBufferMemoryRequirements(c->device, s->buffer, &req);
  VkPhysicalDeviceMemoryProperties mem;
  vkGetPhysicalDeviceMemoryProperties(c->physical, &mem);
  uint32_t type = UINT32_MAX;
  const uint32_t flags = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                         VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
  for (uint32_t i = 0; i < mem.memoryTypeCount; i++) {
    uint32_t f = mem.memoryTypes[i].propertyFlags;
    if ((req.memoryTypeBits & (1u << i)) && (f & flags) == flags) {
      type = i;
      if (!output || (f & VK_MEMORY_PROPERTY_HOST_CACHED_BIT))
        break;
    }
  }
  if (type == UINT32_MAX)
    return false;
  VkMemoryAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                .allocationSize = req.size,
                                .memoryTypeIndex = type};
  TRY(vkAllocateMemory(c->device, &alloc, NULL, &s->memory));
  TRY(vkBindBufferMemory(c->device, s->buffer, s->memory, 0));
  TRY(vkMapMemory(c->device, s->memory, 0, n, 0, &s->mapped));
  s->capacity = n;
  return true;
}

// Counts and indices are generated privately by the Flurry batch builder.
int mesh_dispatch(Context *c, uint32_t w, uint32_t h, const void *tri,
                  size_t nt, const void *offsets, size_t no, const void *ids,
                  size_t ni, void *out, size_t np) {
  if (!c || !w || !h || !nt || !ni || !tri || !offsets || !ids || !out)
    return 0;
  uint32_t x = 1 + (w - 1) / 8, y = 1 + (h - 1) / 8;
  if (x > c->props.limits.maxComputeWorkGroupCount[0] ||
      y > c->props.limits.maxComputeWorkGroupCount[1] || np != (size_t)w * h ||
      no != (size_t)x * y + 1 || nt > UINT32_MAX || ni > UINT32_MAX)
    return 0;
  size_t bytes[] = {nt * 64, no * 4, ni * 4, np * 16};
  const void *src[] = {tri, offsets, ids};
  VkDescriptorBufferInfo infos[4];
  VkWriteDescriptorSet writes[4];
  for (unsigned i = 0; i < 4; i++) {
    Storage *s = &c->buffers[i];
    if (!storage(c, s, bytes[i], i == 3))
      return 0;
    if (i != 3)
      memcpy(s->mapped, src[i], bytes[i]);
    infos[i] = (VkDescriptorBufferInfo){s->buffer, 0, bytes[i]};
    writes[i] = (VkWriteDescriptorSet){
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = c->set,
        .dstBinding = i,
        .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .pBufferInfo = &infos[i]};
  }
  vkUpdateDescriptorSets(c->device, 4, writes, 0, NULL);
  TRY(vkResetCommandPool(c->device, c->pool, 0));
  VkCommandBufferBeginInfo begin = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
      .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
  TRY(vkBeginCommandBuffer(c->cmd, &begin));
  vkCmdBindPipeline(c->cmd, VK_PIPELINE_BIND_POINT_COMPUTE, c->pipeline);
  vkCmdBindDescriptorSets(c->cmd, VK_PIPELINE_BIND_POINT_COMPUTE, c->layout, 0,
                          1, &c->set, 0, NULL);
  uint32_t extent[] = {w, h};
  vkCmdPushConstants(c->cmd, c->layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 8,
                     extent);
  vkCmdDispatch(c->cmd, x, y, 1);
  VkMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                             .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
                             .dstAccessMask = VK_ACCESS_HOST_READ_BIT};
  vkCmdPipelineBarrier(c->cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                       VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0,
                       NULL);
  TRY(vkEndCommandBuffer(c->cmd));
  VkSubmitInfo submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                         .commandBufferCount = 1,
                         .pCommandBuffers = &c->cmd};
  TRY(vkResetFences(c->device, 1, &c->fence));
  TRY(vkQueueSubmit(c->queue, 1, &submit, c->fence));
  TRY(vkWaitForFences(c->device, 1, &c->fence, VK_TRUE, UINT64_MAX));
  memcpy(out, c->buffers[3].mapped, bytes[3]);
  return 1;
}
