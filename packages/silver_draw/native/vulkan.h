// Silver's Vulkan 1.3 Wayland device. Frames contain only Flurry-owned
// immutable spans. Each submission copies them before returning to the UI.
#define VK_USE_PLATFORM_WAYLAND_KHR
#include "dmabuf.h"
#include <stdio.h>
#include <vulkan/vulkan.h>
static const uint32_t glass_code[] =
#include "silver.glass.inc"
    ;
static const uint32_t video_code[] =
#include "silver.video.inc"
    ;
typedef struct {
  SilverDmaFrame frame;
  VkImage image[2];
  VkImageView view[2];
  VkDeviceMemory memory[2];
} DmaImage;
static const uint32_t vertex_code[] =
#include "silver.vert.inc"
    ;
static const uint32_t fragment_code[] =
#include "silver.frag.inc"
    ;
#include "gpu_frame.h"
#include <dlfcn.h>
typedef struct {
  VkBuffer buffer;
  VkDeviceMemory memory;
  void *map;
  size_t size;
} Upload;
typedef struct {
  VkCommandBuffer cmd;
  VkFence fence;
  VkSemaphore available;
  VkDescriptorSet set;
  Upload data[4];
  DmaImage dma;
  uint64_t commit, overlay;
  bool glass;
  AtlasCursor atlas;
} Flight;
typedef struct {
  VkImage image;
  VkImageView view;
  VkSemaphore finished;
} Target;
typedef struct {
  VkImage image;
  VkImageView view;
  VkDeviceMemory memory;
} Attachment;
typedef struct {
  VkInstance instance;
  VkSurfaceKHR surface;
  VkPhysicalDevice physical;
  VkDevice device;
  uint32_t family;
  VkQueue queue;
  VkPhysicalDeviceMemoryProperties memory;
  VkSwapchainKHR swap;
  VkFormat format;
  VkExtent2D size;
  VkCommandPool pool;
  VkDescriptorSetLayout bindings;
  VkDescriptorPool descriptors;
  VkPipelineLayout layout;
  VkPipeline pipeline, video;
  VkPipeline viewport[5];
  Attachment color, depth, scene;
  VkPipeline glass;
  bool can_copy;
  VkSampler sampler;
  SilverDmaSource *source;
  PFN_vkGetMemoryFdPropertiesKHR fd_props;
  uint64_t imported;
  VkShaderModule shaders[2];
  Target *targets;
  uint32_t n, image, slot;
  Flight flights[2];
  void *module, *web;
  const SilverWebGPU *api;
  bool pending, rebuild;
  struct wl_display *display;
  struct wl_event_queue *events;
  struct wl_surface *wrapped;
  struct wl_callback *tick;
  struct wp_presentation *timing;
  struct PresentationClock *clock;
  int interrupt_fd;
  uint64_t frames, acquire_ns;
} Gpu;

#define CHECK(call)                                                            \
  do {                                                                         \
    VkResult result_ = (call);                                                 \
    if (result_ != VK_SUCCESS) {                                               \
      fprintf(stderr, "Silver Vulkan: %s failed (%d)\n", #call, result_);      \
      return false;                                                            \
    }                                                                          \
  } while (0)

#include "dma_import.h"

static void release_upload(Gpu *g, Upload *b) {
  if (b->map)
    vkUnmapMemory(g->device, b->memory);
  vkDestroyBuffer(g->device, b->buffer, NULL);
  vkFreeMemory(g->device, b->memory, NULL);
  *b = (Upload){0};
}
static void drop_attachment(Gpu *g, Attachment *a) {
  vkDestroyImageView(g->device, a->view, NULL);
  vkDestroyImage(g->device, a->image, NULL);
  vkFreeMemory(g->device, a->memory, NULL);
  *a = (Attachment){0};
}
static void drop_swap(Gpu *g) {
  drop_attachment(g, &g->scene);
  drop_attachment(g, &g->color);
  drop_attachment(g, &g->depth);
  for (uint32_t i = 0; i < g->n; i++) {
    vkDestroyImageView(g->device, g->targets[i].view, NULL);
    vkDestroySemaphore(g->device, g->targets[i].finished, NULL);
  }
  free(g->targets);
  g->targets = NULL;
  g->n = 0;
  vkDestroySwapchainKHR(g->device, g->swap, NULL);
  g->swap = VK_NULL_HANDLE;
}
static void gpu_drop(Gpu *g) {
  if (!g)
    return;
  if (g->web)
    g->api->close(g->web);
  if (g->module)
    dlclose(g->module);
  if (g->device) {
    vkDeviceWaitIdle(g->device);
    drop_swap(g);
    for (int i = 0; i < 2; i++) {
      Flight *f = &g->flights[i];
      dma_clear(g, &f->dma);
      for (int j = 0; j < 4; j++)
        release_upload(g, &f->data[j]);
      vkDestroySemaphore(g->device, f->available, NULL);
      vkDestroyFence(g->device, f->fence, NULL);
      vkDestroyShaderModule(g->device, g->shaders[i], NULL);
    }
    vkDestroyCommandPool(g->device, g->pool, NULL);
    vkDestroyPipeline(g->device, g->pipeline, NULL);
    vkDestroyPipeline(g->device, g->video, NULL);
    vkDestroyPipeline(g->device, g->glass, NULL);
    for (unsigned i = 0; i < 5; i++)
      vkDestroyPipeline(g->device, g->viewport[i], NULL);
    vkDestroySampler(g->device, g->sampler, NULL);
    vkDestroyPipelineLayout(g->device, g->layout, NULL);
    vkDestroyDescriptorPool(g->device, g->descriptors, NULL);
    vkDestroyDescriptorSetLayout(g->device, g->bindings, NULL);
    vkDestroyDevice(g->device, NULL);
  }
  if (g->instance) {
    vkDestroySurfaceKHR(g->instance, g->surface, NULL);
    vkDestroyInstance(g->instance, NULL);
  }
  free(g);
}

static bool select_device(Gpu *g, VkPhysicalDevice device) {
  VkPhysicalDeviceProperties props;
  vkGetPhysicalDeviceProperties(device, &props);
  if (props.apiVersion < VK_API_VERSION_1_3)
    return false;
  VkPhysicalDeviceVulkan13Features v13 = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES};
  VkPhysicalDeviceFeatures2 features = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &v13};
  vkGetPhysicalDeviceFeatures2(device, &features);
  if (!v13.dynamicRendering || !v13.synchronization2)
    return false;
  uint32_t n = 0;
  vkGetPhysicalDeviceQueueFamilyProperties(device, &n, NULL);
  if (!n)
    return false;
  VkQueueFamilyProperties families[n];
  vkGetPhysicalDeviceQueueFamilyProperties(device, &n, families);
  for (uint32_t i = 0; i < n; i++) {
    VkBool32 supported = 0;
    if (!(families[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) ||
        vkGetPhysicalDeviceSurfaceSupportKHR(device, i, g->surface,
                                             &supported) != VK_SUCCESS ||
        !supported)
      continue;
    uint32_t count = 0;
    CHECK(
        vkGetPhysicalDeviceSurfaceFormatsKHR(device, g->surface, &count, NULL));
    if (!count)
      return false;
    VkSurfaceFormatKHR formats[count];
    CHECK(vkGetPhysicalDeviceSurfaceFormatsKHR(device, g->surface, &count,
                                               formats));
    for (uint32_t j = 0; j < count; j++) {
      VkFormat fmt = formats[j].format;
      if (formats[j].colorSpace != VK_COLOR_SPACE_SRGB_NONLINEAR_KHR ||
          (fmt != VK_FORMAT_B8G8R8A8_SRGB && fmt != VK_FORMAT_R8G8B8A8_SRGB))
        continue;
      g->format = fmt;
      g->family = i;
      g->physical = device;
      return true;
    }
  }
  return false;
}

static bool make_pipeline(Gpu *g, VkPipelineShaderStageCreateInfo *stages,
                          int mode, VkPipeline *result) {
  VkPipelineVertexInputStateCreateInfo vi = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
  VkPipelineInputAssemblyStateCreateInfo ia = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
      .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
  VkPipelineViewportStateCreateInfo vp = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
      .viewportCount = 1,
      .scissorCount = 1};
  VkPipelineRasterizationStateCreateInfo rs = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
      .lineWidth = 1};
  VkPipelineMultisampleStateCreateInfo ms = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
      .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT};
  VkPipelineColorBlendAttachmentState blend = {
      .blendEnable = 1,
      .srcColorBlendFactor = VK_BLEND_FACTOR_SRC_ALPHA,
      .dstColorBlendFactor = VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
      .srcAlphaBlendFactor = VK_BLEND_FACTOR_ONE,
      .dstAlphaBlendFactor = VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
      .colorWriteMask = 15};
  VkPipelineColorBlendStateCreateInfo cb = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
      .attachmentCount = 1,
      .pAttachments = &blend};
  VkDynamicState dynamic[] = {VK_DYNAMIC_STATE_VIEWPORT,
                              VK_DYNAMIC_STATE_SCISSOR};
  VkPipelineDynamicStateCreateInfo dyn = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
      .dynamicStateCount = 2,
      .pDynamicStates = dynamic};
  VkPipelineRenderingCreateInfo rendering = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
      .colorAttachmentCount = 1,
      .pColorAttachmentFormats = &g->format};
  VkGraphicsPipelineCreateInfo pipeline = {
      .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
      .pNext = &rendering,
      .stageCount = 2,
      .pStages = stages,
      .pVertexInputState = &vi,
      .pInputAssemblyState = &ia,
      .pViewportState = &vp,
      .pRasterizationState = &rs,
      .pMultisampleState = &ms,
      .pColorBlendState = &cb,
      .pDynamicState = &dyn,
      .layout = g->layout};
  VkPipelineDepthStencilStateCreateInfo z = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
      .depthTestEnable = mode == 1 || mode == 2 || mode == 4,
      .depthWriteEnable = mode == 1 || mode == 4,
      .depthCompareOp = VK_COMPARE_OP_GREATER_OR_EQUAL};
  if (mode >= 0) {
    rendering.depthAttachmentFormat = VK_FORMAT_D32_SFLOAT;
    pipeline.pDepthStencilState = &z;
    ms.rasterizationSamples = VK_SAMPLE_COUNT_8_BIT;
    if (mode == 2)
      ia.topology = VK_PRIMITIVE_TOPOLOGY_LINE_LIST;
    blend.blendEnable = mode == 3;
    if (mode == 4)
      blend.colorWriteMask = 0;
  }
  CHECK(vkCreateGraphicsPipelines(g->device, VK_NULL_HANDLE, 1, &pipeline, NULL,
                                  result));
  return true;
}

static bool gpu_init(Gpu *g, struct wl_display *display,
                     struct wl_surface *surface) {
  VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                           .pApplicationName = "Silver",
                           .apiVersion = VK_API_VERSION_1_3};
  const char *ext[] = {VK_KHR_SURFACE_EXTENSION_NAME,
                       VK_KHR_WAYLAND_SURFACE_EXTENSION_NAME};
  VkInstanceCreateInfo info = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                               .pApplicationInfo = &app,
                               .enabledExtensionCount = 2,
                               .ppEnabledExtensionNames = ext};
  CHECK(vkCreateInstance(&info, NULL, &g->instance));
  VkWaylandSurfaceCreateInfoKHR wayland = {
      .sType = VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
      .display = display,
      .surface = surface};
  CHECK(vkCreateWaylandSurfaceKHR(g->instance, &wayland, NULL, &g->surface));
  uint32_t n = 0;
  CHECK(vkEnumeratePhysicalDevices(g->instance, &n, NULL));
  if (!n)
    return false;
  VkPhysicalDevice devices[n];
  CHECK(vkEnumeratePhysicalDevices(g->instance, &n, devices));
  for (uint32_t i = 0; i < n; i++)
    if (select_device(g, devices[i]))
      break;
  if (!g->physical)
    return false;
  vkGetPhysicalDeviceMemoryProperties(g->physical, &g->memory);
  float priority = 1;
  VkDeviceQueueCreateInfo queue = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = g->family,
      .queueCount = 1,
      .pQueuePriorities = &priority};
  VkPhysicalDeviceVulkan13Features v13 = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES,
      .dynamicRendering = 1,
      .synchronization2 = 1};
  const char *extensions[] = {VK_KHR_SWAPCHAIN_EXTENSION_NAME,
                              VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME,
                              VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME,
                              VK_EXT_IMAGE_DRM_FORMAT_MODIFIER_EXTENSION_NAME,
                              VK_EXT_QUEUE_FAMILY_FOREIGN_EXTENSION_NAME};
  uint32_t count = 0;
  CHECK(vkEnumerateDeviceExtensionProperties(g->physical, NULL, &count, NULL));
  VkExtensionProperties available[count ? count : 1];
  CHECK(vkEnumerateDeviceExtensionProperties(g->physical, NULL, &count,
                                             available));
  bool dma = true;
  for (unsigned i = 1; i < 5; i++) {
    bool found = false;
    for (unsigned j = 0; j < count; j++)
      if (!strcmp(available[j].extensionName, extensions[i]))
        found = true;
    dma &= found;
  }
  VkDeviceCreateInfo device = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                               .pNext = &v13,
                               .queueCreateInfoCount = 1,
                               .pQueueCreateInfos = &queue,
                               .enabledExtensionCount = dma ? 5 : 1,
                               .ppEnabledExtensionNames = extensions};
  CHECK(vkCreateDevice(g->physical, &device, NULL, &g->device));
  vkGetDeviceQueue(g->device, g->family, 0, &g->queue);
  VkCommandPoolCreateInfo pool = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
      .queueFamilyIndex = g->family};
  CHECK(vkCreateCommandPool(g->device, &pool, NULL, &g->pool));
  if (dma)
    g->fd_props = (PFN_vkGetMemoryFdPropertiesKHR)vkGetDeviceProcAddr(
        g->device, "vkGetMemoryFdPropertiesKHR");
  VkDescriptorSetLayoutBinding binds[7];
  for (int i = 0; i < 4; i++)
    binds[i] = (VkDescriptorSetLayoutBinding){
        i, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1,
        VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, NULL};
  for (int i = 4; i < 7; i++)
    binds[i] = (VkDescriptorSetLayoutBinding){
        i, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1,
        VK_SHADER_STAGE_FRAGMENT_BIT, NULL};
  if (!dma)
    binds[4] = binds[6];
  VkDescriptorSetLayoutCreateInfo descriptor = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
      .bindingCount = dma ? 7 : 5,
      .pBindings = binds};
  CHECK(
      vkCreateDescriptorSetLayout(g->device, &descriptor, NULL, &g->bindings));
  VkDescriptorPoolSize capacity[] = {
      {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 8},
      {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 6}};
  VkDescriptorPoolCreateInfo dp = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets = 2,
      .poolSizeCount = 2,
      .pPoolSizes = capacity};
  CHECK(vkCreateDescriptorPool(g->device, &dp, NULL, &g->descriptors));
  VkPushConstantRange range = {
      VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 32};
  VkPipelineLayoutCreateInfo layout = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .setLayoutCount = 1,
      .pSetLayouts = &g->bindings,
      .pushConstantRangeCount = 1,
      .pPushConstantRanges = &range};
  CHECK(vkCreatePipelineLayout(g->device, &layout, NULL, &g->layout));
  VkPipelineShaderStageCreateInfo stages[2];
  for (int i = 0; i < 2; i++) {
    Flight *f = &g->flights[i];
    VkCommandBufferAllocateInfo commands = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = g->pool,
        .commandBufferCount = 1};
    CHECK(vkAllocateCommandBuffers(g->device, &commands, &f->cmd));
    VkDescriptorSetAllocateInfo alloc = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = g->descriptors,
        .descriptorSetCount = 1,
        .pSetLayouts = &g->bindings};
    CHECK(vkAllocateDescriptorSets(g->device, &alloc, &f->set));
    VkFenceCreateInfo fence = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
                               .flags = VK_FENCE_CREATE_SIGNALED_BIT};
    CHECK(vkCreateFence(g->device, &fence, NULL, &f->fence));
    VkSemaphoreCreateInfo sem = {.sType =
                                     VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    CHECK(vkCreateSemaphore(g->device, &sem, NULL, &f->available));
    VkShaderModuleCreateInfo module = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = i ? sizeof fragment_code : sizeof vertex_code,
        .pCode = i ? fragment_code : vertex_code};
    CHECK(vkCreateShaderModule(g->device, &module, NULL, &g->shaders[i]));
    stages[i] = (VkPipelineShaderStageCreateInfo){
        .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
        .stage = i ? VK_SHADER_STAGE_FRAGMENT_BIT : VK_SHADER_STAGE_VERTEX_BIT,
        .module = g->shaders[i],
        .pName = "main"};
  }
  if (!make_pipeline(g, stages, -1, &g->pipeline))
    return false;
  {
    VkSamplerCreateInfo sampler = {
        .sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        .magFilter = VK_FILTER_LINEAR,
        .minFilter = VK_FILTER_LINEAR,
        .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE};
    CHECK(vkCreateSampler(g->device, &sampler, NULL, &g->sampler));
    VkShaderModuleCreateInfo m = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = sizeof glass_code,
        .pCode = glass_code};
    CHECK(vkCreateShaderModule(g->device, &m, NULL, &stages[1].module));
    bool ok = make_pipeline(g, stages, -1, &g->glass);
    vkDestroyShaderModule(g->device, stages[1].module, NULL);
    if (!ok)
      return false;
  }
  if (dma) {
    VkShaderModuleCreateInfo module = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = sizeof video_code,
        .pCode = video_code};
    CHECK(vkCreateShaderModule(g->device, &module, NULL, &stages[1].module));
    bool ok = make_pipeline(g, stages, -1, &g->video);
    vkDestroyShaderModule(g->device, stages[1].module, NULL);
    if (!ok)
      return false;
  }
  return true;
}

static bool create_swap(Gpu *g, uint32_t w, uint32_t h) {
  CHECK(vkDeviceWaitIdle(g->device));
  drop_swap(g);
  VkSurfaceCapabilitiesKHR caps;
  CHECK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g->physical, g->surface,
                                                  &caps));
  // FIFO with two flight slots needs no extra image when WSI already
  // requires triple buffering or more. Respect a smaller advertised cap.
  uint32_t count = caps.minImageCount < 3 ? 3 : caps.minImageCount;
  if (caps.maxImageCount && count > caps.maxImageCount)
    count = caps.maxImageCount;
  if (w < caps.minImageExtent.width || h < caps.minImageExtent.height ||
      w > caps.maxImageExtent.width || h > caps.maxImageExtent.height)
    return false;
  g->can_copy =
      (caps.supportedUsageFlags & VK_IMAGE_USAGE_TRANSFER_SRC_BIT) != 0;
  g->size = (VkExtent2D){w, h};
  VkSwapchainCreateInfoKHR ci = {
      .sType = VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
      .surface = g->surface,
      .minImageCount = count,
      .imageFormat = g->format,
      .imageColorSpace = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR,
      .imageExtent = g->size,
      .imageArrayLayers = 1,
      .imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT |
                    (g->can_copy ? VK_IMAGE_USAGE_TRANSFER_SRC_BIT : 0),
      .imageSharingMode = VK_SHARING_MODE_EXCLUSIVE,
      .preTransform = caps.currentTransform,
      .compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
      .presentMode = VK_PRESENT_MODE_FIFO_KHR,
      .clipped = VK_TRUE};
  CHECK(vkCreateSwapchainKHR(g->device, &ci, NULL, &g->swap));
  CHECK(vkGetSwapchainImagesKHR(g->device, g->swap, &count, NULL));
  VkImage images[count];
  CHECK(vkGetSwapchainImagesKHR(g->device, g->swap, &count, images));
  g->targets = calloc(count, sizeof(Target));
  if (!g->targets)
    return false;
  g->n = count;
  for (uint32_t i = 0; i < count; i++) {
    Target *t = &g->targets[i];
    t->image = images[i];
    VkImageViewCreateInfo view = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        .image = t->image,
        .viewType = VK_IMAGE_VIEW_TYPE_2D,
        .format = g->format,
        .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    CHECK(vkCreateImageView(g->device, &view, NULL, &t->view));
    VkSemaphoreCreateInfo sem = {.sType =
                                     VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    CHECK(vkCreateSemaphore(g->device, &sem, NULL, &t->finished));
  }
  g->rebuild = false;
  return true;
}
static bool upload(Gpu *g, Flight *f, int binding, const void *src, size_t n) {
  Upload *b = &f->data[binding];
  if (!b->buffer || b->size < n) {
    release_upload(g, b);
    b->size = (n + 4095) & ~(size_t)4095;
    if (!b->size)
      b->size = 4096;
    VkBufferCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                             .size = b->size,
                             .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
    CHECK(vkCreateBuffer(g->device, &ci, NULL, &b->buffer));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(g->device, b->buffer, &req);
    VkMemoryPropertyFlags flags = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                  VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    uint32_t i = 0;
    for (; i < g->memory.memoryTypeCount; i++)
      if ((req.memoryTypeBits & (1u << i)) &&
          (g->memory.memoryTypes[i].propertyFlags & flags) == flags)
        break;
    if (i == g->memory.memoryTypeCount)
      return false;
    VkMemoryAllocateInfo alloc = {.sType =
                                      VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                  .allocationSize = req.size,
                                  .memoryTypeIndex = i};
    CHECK(vkAllocateMemory(g->device, &alloc, NULL, &b->memory));
    CHECK(vkBindBufferMemory(g->device, b->buffer, b->memory, 0));
    CHECK(vkMapMemory(g->device, b->memory, 0, b->size, 0, &b->map));
    VkDescriptorBufferInfo info = {b->buffer, 0, b->size};
    VkWriteDescriptorSet write = {
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = f->set,
        .dstBinding = binding,
        .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .pBufferInfo = &info};
    vkUpdateDescriptorSets(g->device, 1, &write, 0, NULL);
  }
  if (n)
    memcpy(b->map, src, n);
  return true;
}

static void barrier(VkCommandBuffer cmd, VkImage image, bool present) {
  VkImageMemoryBarrier2 b = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
      .srcStageMask = present ? VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT
                              : VK_PIPELINE_STAGE_2_NONE,
      .srcAccessMask = present ? VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT : 0,
      .dstStageMask = present ? VK_PIPELINE_STAGE_2_NONE
                              : VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
      .dstAccessMask = present ? 0 : VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
      .oldLayout = present ? VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL
                           : VK_IMAGE_LAYOUT_UNDEFINED,
      .newLayout = present ? VK_IMAGE_LAYOUT_PRESENT_SRC_KHR
                           : VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
      .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .image = image,
      .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
  VkDependencyInfo info = {.sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                           .imageMemoryBarrierCount = 1,
                           .pImageMemoryBarriers = &b};
  vkCmdPipelineBarrier2(cmd, &info);
}

#include "viewport.h"
// Uses the shared attachment allocator above.
#include "glass.h"
// The slot fence has signalled and these mappings are host coherent.
static bool upload_atlas(Gpu *g, Flight *f, const GpuFrame *frame) {
  if (!atlas_continues(f->atlas, frame)) {
    f->atlas = (AtlasCursor){0};
    if (!upload(g, f, 1, frame->mask, (size_t)frame->mask_w * frame->mask_h) ||
        !upload(g, f, 2, frame->color,
                (size_t)frame->color_w * frame->color_h * 4))
      return false;
  } else {
    for (uint32_t i = f->atlas.entries; i < frame->entries; ++i) {
      AtlasRegion r = frame->regions[i];
      if (!r.w || !r.h)
        continue;
      AtlasPatch p;
      if (!atlas_patch(frame, r, &p))
        return false;
      Upload *b = &f->data[p.binding];
      if (p.offset + (p.rows - 1) * p.stride + p.bytes > b->size)
        return false;
      for (size_t row = 0; row < p.rows; ++row) {
        size_t off = p.offset + row * p.stride;
        memcpy((uint8_t *)b->map + off, p.src + off, p.bytes);
      }
    }
  }
  f->atlas = atlas_cursor(frame);
  return true;
}

uint64_t sw_now_ns(void);
int sw_gpu_wait(Gpu *g);

// Exclusive submission by either the compositor or the UI viewport owner.
static int draw_frame(Gpu *g, const GpuFrame *frame,
                      const ViewportFrame *mesh) {
  if (!g || !frame || g->pending)
    return 0;
  if (g->web) {
    g->pending = g->api->draw(g->web, frame);
    return g->pending;
  }
  Flight *f = &g->flights[g->slot];
  CHECK(vkWaitForFences(g->device, 1, &f->fence, VK_TRUE, 2000000000ull));
  if (g->rebuild || !g->swap || g->size.width != frame->width ||
      g->size.height != frame->height)
    if (!create_swap(g, frame->width, frame->height))
      return 0;
  bool video = false;
  if (mesh) {
    if (!viewport_upload(g, f, mesh))
      return 0;
    f->commit = 0;
    f->atlas = (AtlasCursor){0};
  } else {
    f->overlay = 0;
    // Two fence-backed slots each upload the immutable scene once per commit.
    if (!frame->commit || f->commit != frame->commit) {
      if (!upload(g, f, 0, frame->instances, (size_t)frame->count * 144))
        return 0;
      f->glass = false;
      if (g->can_copy) {
        for (uint32_t i = 0; i < frame->count; ++i) {
          if (glass_at(frame, i)) {
            f->glass = true;
            break;
          }
        }
      }
      f->commit = frame->commit;
    }
    if (f->glass && !glass_bind(g, f))
      return 0;
    if (!upload(g, f, 3, frame->layers, (size_t)frame->layer_count * 48))
      return 0;
    if (!upload_atlas(g, f, frame))
      return 0;
    if (g->source && !dma_update(g, f))
      return 0;
    video = f->dma.frame.serial != 0;
  }
  // Pre-render only into an immediately available image. When occluded,
  // stay in the interruptible callback wait instead of blocking in WSI.
  uint64_t acquire_start = mesh ? sw_now_ns() : 0;
  VkResult r =
      vkAcquireNextImageKHR(g->device, g->swap, g->tick ? 0 : 2000000000ull,
                            f->available, VK_NULL_HANDLE, &g->image);
  if (g->tick && (r == VK_NOT_READY || r == VK_TIMEOUT)) {
    if (!sw_gpu_wait(g))
      return 0;
    r = vkAcquireNextImageKHR(g->device, g->swap, 2000000000ull, f->available,
                              VK_NULL_HANDLE, &g->image);
  }
  if (r == VK_ERROR_OUT_OF_DATE_KHR) {
    if (!create_swap(g, frame->width, frame->height))
      return 0;
    r = vkAcquireNextImageKHR(g->device, g->swap, 2000000000ull, f->available,
                              VK_NULL_HANDLE, &g->image);
  }
  if (mesh)
    g->acquire_ns = sw_now_ns() - acquire_start;
  if (r != VK_SUCCESS && r != VK_SUBOPTIMAL_KHR)
    return 0;
  if (mesh && !viewport_targets(g))
    return 0;
  Target *t = &g->targets[g->image];
  VkCommandBuffer cmd = f->cmd;
  CHECK(vkResetCommandBuffer(cmd, 0));
  VkCommandBufferBeginInfo begin = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
      .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
  CHECK(vkBeginCommandBuffer(cmd, &begin));
  if (video)
    dma_barrier(g, f, true);
  barrier(cmd, t->image, false);
  if (mesh) {
    viewport_record(g, f, t, mesh);
  } else {
    VkRenderingAttachmentInfo att = {
        .sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
        .imageView = t->view,
        .imageLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
        .storeOp = VK_ATTACHMENT_STORE_OP_STORE};
    memcpy(att.clearValue.color.float32, frame->clear, sizeof(frame->clear));
    VkRect2D area = {{0, 0}, g->size};
    VkRenderingInfo rendering = {.sType = VK_STRUCTURE_TYPE_RENDERING_INFO,
                                 .renderArea = area,
                                 .layerCount = 1,
                                 .colorAttachmentCount = 1,
                                 .pColorAttachments = &att};
    vkCmdBeginRendering(cmd, &rendering);
    VkViewport vp = {0, 0, g->size.width, g->size.height, 0, 1};
    vkCmdSetViewport(cmd, 0, 1, &vp);
    vkCmdSetScissor(cmd, 0, 1, &area);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, g->pipeline);
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, g->layout, 0,
                            1, &f->set, 0, NULL);
    struct {
      float width, height;
      uint32_t mw, cw;
    } push = {frame->width, frame->height, frame->mask_w, frame->color_w};
    vkCmdPushConstants(cmd, g->layout,
                       VK_SHADER_STAGE_VERTEX_BIT |
                           VK_SHADER_STAGE_FRAGMENT_BIT,
                       0, sizeof push, &push);
    uint32_t first = 0;
    if (video) {
      SilverDmaFrame *v = &f->dma.frame;
      float params[4] = {(float)v->visible_w / v->width,
                         (float)v->visible_h / v->height, v->aspect,
                         (float)((v->bt709 ? 1 : 0) | (v->full_range ? 2 : 0) |
                                 (v->bits == 10 ? 4 : 0))};
      vkCmdPushConstants(cmd, g->layout,
                         VK_SHADER_STAGE_VERTEX_BIT |
                             VK_SHADER_STAGE_FRAGMENT_BIT,
                         16, sizeof params, params);
    }
    if (video || f->glass) {
      for (uint32_t i = 0; i < frame->count; i++) {
        uint32_t kind;
        memcpy(&kind, (const char *)frame->instances + 144ull * i + 128,
               sizeof kind);
        bool glass = f->glass && glass_at(frame, i);
        if (!glass && (!video || kind != 5))
          continue;
        if (i > first)
          vkCmdDraw(cmd, 6, i - first, 0, first);
        if (glass) {
          vkCmdEndRendering(cmd);
          glass_snapshot(g, cmd, t->image);
          att.loadOp = VK_ATTACHMENT_LOAD_OP_LOAD;
          vkCmdBeginRendering(cmd, &rendering);
        }
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS,
                          glass ? g->glass : g->video);
        vkCmdDraw(cmd, 6, 1, 0, i);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, g->pipeline);
        first = i + 1;
      }
    }
    if (first < frame->count)
      vkCmdDraw(cmd, 6, frame->count - first, 0, first);
    vkCmdEndRendering(cmd);
  }
  if (video)
    dma_barrier(g, f, false);
  barrier(cmd, t->image, true);
  CHECK(vkEndCommandBuffer(cmd));
  VkSemaphoreSubmitInfo wait = {
      .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
      .semaphore = f->available,
      .stageMask = VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT};
  VkSemaphoreSubmitInfo signal = {
      .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
      .semaphore = t->finished,
      .stageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT};
  VkCommandBufferSubmitInfo command = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
      .commandBuffer = cmd};
  VkSubmitInfo2 submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
                          .waitSemaphoreInfoCount = 1,
                          .pWaitSemaphoreInfos = &wait,
                          .commandBufferInfoCount = 1,
                          .pCommandBufferInfos = &command,
                          .signalSemaphoreInfoCount = 1,
                          .pSignalSemaphoreInfos = &signal};
  CHECK(vkResetFences(g->device, 1, &f->fence));
  CHECK(vkQueueSubmit2(g->queue, 1, &submit, f->fence));
  g->pending = true;
  if (!g->frames++ && !mesh && getenv("SILVER_TRACE"))
    fprintf(stderr, "Silver Vulkan vkQueueSubmit2: %ux%u, %u SDF instances\n",
            frame->width, frame->height, frame->count);
  return 1;
}
// Old clients borrow only the original prefix and always supply full planes.
int sw_gpu_draw(Gpu *g, const void *prefix) {
  GpuFrame frame = {0};
  if (!prefix)
    return 0;
  memcpy(&frame, prefix, offsetof(GpuFrame, atlas_id));
  return draw_frame(g, &frame, NULL);
}
int sw_gpu_draw_v2(Gpu *g, const GpuFrame *frame) {
  return draw_frame(g, frame, NULL);
}
static bool gpu_present(Gpu *g) {
  if (g->web) {
    g->pending = false;
    g->frames++;
    return g->api->present(g->web);
  }
  VkPresentInfoKHR info = {.sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                           .waitSemaphoreCount = 1,
                           .pWaitSemaphores = &g->targets[g->image].finished,
                           .swapchainCount = 1,
                           .pSwapchains = &g->swap,
                           .pImageIndices = &g->image};
  VkResult r = vkQueuePresentKHR(g->queue, &info);
  g->pending = false;
  g->slot ^= 1;
  g->rebuild = r == VK_ERROR_OUT_OF_DATE_KHR || r == VK_SUBOPTIMAL_KHR;
  return r == VK_SUCCESS || g->rebuild;
}
#undef CHECK
