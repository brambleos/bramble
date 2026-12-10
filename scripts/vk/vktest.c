#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <vulkan/vulkan.h>
#include <vulkan/vulkan_bramble.h>

#include "bramble.h"
#include "fill.comp.h"
#include "tri.frag.h"
#include "tri.vert.h"

#define W 64
#define H 64

static int bad;
static VkInstance inst;
static VkPhysicalDevice gpu;
static VkDevice dev;
static VkQueue queue;
static uint32_t family;
static VkCommandPool pool;

static void check(int ok, const char *what)
{
    printf("%s %s\n", ok ? "ok" : "BAD", what);
    bad += !ok;
}

static double now(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static int near(int a, int b, int slack)
{
    return a - b <= slack && b - a <= slack;
}

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want)
{
    VkPhysicalDeviceMemoryProperties mp;
    vkGetPhysicalDeviceMemoryProperties(gpu, &mp);
    for (uint32_t i = 0; i < mp.memoryTypeCount; i++)
        if ((bits & (1u << i)) && (mp.memoryTypes[i].propertyFlags & want) == want)
            return i;
    return 0;
}

static VkBuffer host_buffer(VkDeviceSize size, VkBufferUsageFlags usage, VkDeviceMemory *mem, void **map)
{
    VkBufferCreateInfo bi = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = usage,
                             .sharingMode = VK_SHARING_MODE_EXCLUSIVE};
    VkBuffer buf = VK_NULL_HANDLE;
    VkMemoryRequirements req;
    vkCreateBuffer(dev, &bi, NULL, &buf);
    vkGetBufferMemoryRequirements(dev, buf, &req);
    VkMemoryAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size,
                               .memoryTypeIndex = memory_type(req.memoryTypeBits,
                                                              VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)};
    vkAllocateMemory(dev, &ai, NULL, mem);
    vkBindBufferMemory(dev, buf, *mem, 0);
    vkMapMemory(dev, *mem, 0, VK_WHOLE_SIZE, 0, map);
    return buf;
}

static VkShaderModule shader(const uint32_t *code, size_t size)
{
    VkShaderModuleCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = size, .pCode = code};
    VkShaderModule m = VK_NULL_HANDLE;
    vkCreateShaderModule(dev, &ci, NULL, &m);
    return m;
}

static VkCommandBuffer begin(void)
{
    VkCommandBufferAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool,
                                      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
    VkCommandBufferBeginInfo bi = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                                   .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
    VkCommandBuffer cb = VK_NULL_HANDLE;
    vkAllocateCommandBuffers(dev, &ai, &cb);
    vkBeginCommandBuffer(cb, &bi);
    return cb;
}

static VkResult finish(VkCommandBuffer cb)
{
    VkFenceCreateInfo fi = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkSubmitInfo si = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cb};
    VkFence fence = VK_NULL_HANDLE;
    VkResult r;
    vkEndCommandBuffer(cb);
    vkCreateFence(dev, &fi, NULL, &fence);
    r = vkQueueSubmit(queue, 1, &si, fence);
    if (r == VK_SUCCESS)
        r = vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX);
    vkDestroyFence(dev, fence, NULL);
    vkFreeCommandBuffers(dev, pool, 1, &cb);
    return r;
}

static void barrier(VkCommandBuffer cb, VkImage image, VkImageLayout from, VkImageLayout to)
{
    VkImageMemoryBarrier b = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                              .srcAccessMask = VK_ACCESS_MEMORY_WRITE_BIT,
                              .dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT,
                              .oldLayout = from,
                              .newLayout = to,
                              .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                              .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                              .image = image,
                              .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, NULL, 0, NULL, 1, &b);
}

static int has(const VkExtensionProperties *ext, uint32_t n, const char *name)
{
    for (uint32_t i = 0; i < n; i++)
        if (strcmp(ext[i].extensionName, name) == 0)
            return 1;
    return 0;
}

static int setup(void)
{
    uint32_t version = 0, n = 0;
    VkResult r;
    vkEnumerateInstanceVersion(&version);
    printf("   instance version %u.%u.%u\n", VK_API_VERSION_MAJOR(version), VK_API_VERSION_MINOR(version), VK_API_VERSION_PATCH(version));
    check(version >= VK_API_VERSION_1_3, "vkEnumerateInstanceVersion reports Vulkan 1.3 or later");
    vkEnumerateInstanceExtensionProperties(NULL, &n, NULL);
    VkExtensionProperties *ext = calloc(n + 1, sizeof *ext);
    vkEnumerateInstanceExtensionProperties(NULL, &n, ext);
    check(has(ext, n, VK_KHR_SURFACE_EXTENSION_NAME) && has(ext, n, VK_EXT_HEADLESS_SURFACE_EXTENSION_NAME),
          "instance extensions include VK_KHR_surface and VK_EXT_headless_surface");
    free(ext);
    const char *inst_ext[] = {VK_KHR_SURFACE_EXTENSION_NAME, VK_EXT_HEADLESS_SURFACE_EXTENSION_NAME};
    VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "vk-test", .apiVersion = VK_API_VERSION_1_3};
    VkInstanceCreateInfo ici = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app,
                                .enabledExtensionCount = 2, .ppEnabledExtensionNames = inst_ext};
    check(vkCreateInstance(&ici, NULL, &inst) == VK_SUCCESS, "vkCreateInstance with the surface extensions");
    if (!inst)
        return 0;
    n = 1;
    r = vkEnumeratePhysicalDevices(inst, &n, &gpu);
    check((r == VK_SUCCESS || r == VK_INCOMPLETE) && n == 1 && gpu, "a physical device");
    if (!gpu)
        return 0;
    VkPhysicalDeviceDriverProperties driver = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &driver};
    vkGetPhysicalDeviceProperties2(gpu, &props);
    printf("   device %s, Vulkan %u.%u.%u, driver %s %s\n", props.properties.deviceName,
           VK_API_VERSION_MAJOR(props.properties.apiVersion), VK_API_VERSION_MINOR(props.properties.apiVersion),
           VK_API_VERSION_PATCH(props.properties.apiVersion), driver.driverName, driver.driverInfo);
    check(strstr(props.properties.deviceName, "llvmpipe") && props.properties.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU,
          "the device is lavapipe on llvmpipe");
    VkQueueFamilyProperties qf[8];
    n = 8;
    vkGetPhysicalDeviceQueueFamilyProperties(gpu, &n, qf);
    family = UINT32_MAX;
    for (uint32_t i = 0; i < n && family == UINT32_MAX; i++)
        if ((qf[i].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) == (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT))
            family = i;
    check(family != UINT32_MAX, "a graphics and compute queue family");
    if (family == UINT32_MAX)
        return 0;
    n = 0;
    vkEnumerateDeviceExtensionProperties(gpu, NULL, &n, NULL);
    ext = calloc(n + 1, sizeof *ext);
    vkEnumerateDeviceExtensionProperties(gpu, NULL, &n, ext);
    check(has(ext, n, VK_KHR_SWAPCHAIN_EXTENSION_NAME), "the device offers VK_KHR_swapchain");
    free(ext);
    float priority = 1.0f;
    const char *dev_ext[] = {VK_KHR_SWAPCHAIN_EXTENSION_NAME};
    VkPhysicalDeviceVulkan13Features v13 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES, .dynamicRendering = VK_TRUE};
    VkDeviceQueueCreateInfo qci = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = family,
                                   .queueCount = 1, .pQueuePriorities = &priority};
    VkDeviceCreateInfo dci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &v13, .queueCreateInfoCount = 1,
                              .pQueueCreateInfos = &qci, .enabledExtensionCount = 1, .ppEnabledExtensionNames = dev_ext};
    check(vkCreateDevice(gpu, &dci, NULL, &dev) == VK_SUCCESS, "vkCreateDevice with VK_KHR_swapchain and dynamic rendering");
    if (!dev)
        return 0;
    vkGetDeviceQueue(dev, family, 0, &queue);
    VkCommandPoolCreateInfo pci = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = family};
    vkCreateCommandPool(dev, &pci, NULL, &pool);
    return queue && pool;
}

static void draw(void)
{
    VkImageCreateInfo ii = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType = VK_IMAGE_TYPE_2D,
                            .format = VK_FORMAT_R8G8B8A8_UNORM, .extent = {W, H, 1}, .mipLevels = 1, .arrayLayers = 1,
                            .samples = VK_SAMPLE_COUNT_1_BIT, .tiling = VK_IMAGE_TILING_OPTIMAL,
                            .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                            .sharingMode = VK_SHARING_MODE_EXCLUSIVE, .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED};
    VkImage image = VK_NULL_HANDLE;
    VkMemoryRequirements req;
    VkDeviceMemory image_mem = VK_NULL_HANDLE, out_mem = VK_NULL_HANDLE;
    vkCreateImage(dev, &ii, NULL, &image);
    vkGetImageMemoryRequirements(dev, image, &req);
    VkMemoryAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size,
                               .memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)};
    vkAllocateMemory(dev, &ai, NULL, &image_mem);
    vkBindImageMemory(dev, image, image_mem, 0);
    VkImageViewCreateInfo vi = {.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, .image = image, .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                .format = ii.format, .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    VkImageView view = VK_NULL_HANDLE;
    vkCreateImageView(dev, &vi, NULL, &view);
    unsigned char *px = NULL;
    VkBuffer out = host_buffer(W * H * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &out_mem, (void **)&px);

    VkPushConstantRange range = {VK_SHADER_STAGE_FRAGMENT_BIT, 0, 20};
    VkPipelineLayoutCreateInfo lci = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .pushConstantRangeCount = 1,
                                      .pPushConstantRanges = &range};
    VkPipelineLayout layout = VK_NULL_HANDLE;
    vkCreatePipelineLayout(dev, &lci, NULL, &layout);
    VkShaderModule vs = shader(tri_vert, sizeof tri_vert), fs = shader(tri_frag, sizeof tri_frag);
    VkPipelineShaderStageCreateInfo stages[2] = {
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vs, .pName = "main"},
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fs, .pName = "main"}};
    VkPipelineVertexInputStateCreateInfo vin = {.sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia = {.sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                                                 .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport = {0, 0, W, H, 0, 1};
    VkRect2D scissor = {{0, 0}, {W, H}};
    VkPipelineViewportStateCreateInfo vp = {.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, .viewportCount = 1,
                                            .pViewports = &viewport, .scissorCount = 1, .pScissors = &scissor};
    VkPipelineRasterizationStateCreateInfo rs = {.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                                                 .polygonMode = VK_POLYGON_MODE_FILL, .cullMode = VK_CULL_MODE_NONE,
                                                 .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE, .lineWidth = 1.0f};
    VkPipelineMultisampleStateCreateInfo ms = {.sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
                                               .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT};
    VkPipelineColorBlendAttachmentState blend = {.colorWriteMask = 0xf};
    VkPipelineColorBlendStateCreateInfo cb_state = {.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                                                    .attachmentCount = 1, .pAttachments = &blend};
    VkPipelineRenderingCreateInfo rendering = {.sType = VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO, .colorAttachmentCount = 1,
                                               .pColorAttachmentFormats = &ii.format};
    VkGraphicsPipelineCreateInfo gci = {.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, .pNext = &rendering,
                                        .stageCount = 2, .pStages = stages, .pVertexInputState = &vin, .pInputAssemblyState = &ia,
                                        .pViewportState = &vp, .pRasterizationState = &rs, .pMultisampleState = &ms,
                                        .pColorBlendState = &cb_state, .layout = layout};
    VkPipeline pipe = VK_NULL_HANDLE;
    double t = now();
    check(vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gci, NULL, &pipe) == VK_SUCCESS && pipe,
          "a graphics pipeline compiles from SPIR-V");
    printf("   graphics pipeline built in %.2f s\n", now() - t);
    if (!pipe)
        return;

    float push[2][5] = {{1.0f, 0.5f, 0.0f, 1.0f, 0.0f}, {0.0f, 0.0f, 0.0f, 1.0f, 1.0f}};
    for (int pass = 0; pass < 2; pass++) {
        VkCommandBuffer cb = begin();
        barrier(cb, image, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
        VkRenderingAttachmentInfo color = {.sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO, .imageView = view,
                                           .imageLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                                           .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
                                           .clearValue = {.color = {{0.0f, 0.0f, 1.0f, 1.0f}}}};
        VkRenderingInfo ri = {.sType = VK_STRUCTURE_TYPE_RENDERING_INFO, .renderArea = scissor, .layerCount = 1,
                              .colorAttachmentCount = 1, .pColorAttachments = &color};
        vkCmdBeginRendering(cb, &ri);
        vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        vkCmdPushConstants(cb, layout, VK_SHADER_STAGE_FRAGMENT_BIT, 0, sizeof push[pass], push[pass]);
        vkCmdDraw(cb, 3, 1, 0, 0);
        vkCmdEndRendering(cb);
        barrier(cb, image, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        VkBufferImageCopy copy = {.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, .imageExtent = {W, H, 1}};
        vkCmdCopyImageToBuffer(cb, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, out, 1, &copy);
        check(finish(cb) == VK_SUCCESS, pass ? "a second frame with interpolated colours renders" : "a triangle renders and copies back");
        unsigned char *c = px, *m = px + (32 * W + 32) * 4, *b = px + (60 * W + 2) * 4;
        printf("   corner %d %d %d %d, middle %d %d %d %d\n", c[0], c[1], c[2], c[3], m[0], m[1], m[2], m[3]);
        check(c[0] == 0 && c[1] == 0 && c[2] == 255 && c[3] == 255 && b[0] == 0 && b[1] == 0 && b[2] == 255,
              "pixels outside the triangle keep the clear colour");
        if (pass == 0)
            check(m[0] == 255 && near(m[1], 128, 1) && m[2] == 0 && m[3] == 255, "pixels inside the triangle have the pushed colour");
        else {
            unsigned char *top = px + (8 * W + 32) * 4;
            check(m[2] > m[0] && m[2] > 60 && top[0] + top[1] > 200 && top[2] < 100,
                  "vertex colours are interpolated across the triangle");
        }
    }
    vkDestroyPipeline(dev, pipe, NULL);
    vkDestroyPipelineLayout(dev, layout, NULL);
    vkDestroyShaderModule(dev, vs, NULL);
    vkDestroyShaderModule(dev, fs, NULL);
    vkDestroyImageView(dev, view, NULL);
    vkDestroyImage(dev, image, NULL);
    vkFreeMemory(dev, image_mem, NULL);
    vkDestroyBuffer(dev, out, NULL);
    vkFreeMemory(dev, out_mem, NULL);
}

static void compute(void)
{
    VkDescriptorSetLayoutBinding binding = {0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL};
    VkDescriptorSetLayoutCreateInfo dli = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 1,
                                           .pBindings = &binding};
    VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
    vkCreateDescriptorSetLayout(dev, &dli, NULL, &dsl);
    VkPipelineLayoutCreateInfo lci = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &dsl};
    VkPipelineLayout layout = VK_NULL_HANDLE;
    vkCreatePipelineLayout(dev, &lci, NULL, &layout);
    VkShaderModule cs = shader(fill_comp, sizeof fill_comp);
    VkComputePipelineCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
                                      .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                                                .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = cs, .pName = "main"},
                                      .layout = layout};
    VkPipeline pipe = VK_NULL_HANDLE;
    check(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &ci, NULL, &pipe) == VK_SUCCESS && pipe, "a compute pipeline compiles");
    VkDescriptorPoolSize size = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1};
    VkDescriptorPoolCreateInfo pci = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, .maxSets = 1, .poolSizeCount = 1,
                                      .pPoolSizes = &size};
    VkDescriptorPool dp = VK_NULL_HANDLE;
    vkCreateDescriptorPool(dev, &pci, NULL, &dp);
    VkDescriptorSetAllocateInfo sai = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, .descriptorPool = dp,
                                       .descriptorSetCount = 1, .pSetLayouts = &dsl};
    VkDescriptorSet set = VK_NULL_HANDLE;
    vkAllocateDescriptorSets(dev, &sai, &set);
    VkDeviceMemory mem = VK_NULL_HANDLE;
    uint32_t *v = NULL;
    VkBuffer buf = host_buffer(256 * 4, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, &mem, (void **)&v);
    memset(v, 0, 256 * 4);
    VkDescriptorBufferInfo dbi = {buf, 0, VK_WHOLE_SIZE};
    VkWriteDescriptorSet w = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .descriptorCount = 1,
                              .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &dbi};
    vkUpdateDescriptorSets(dev, 1, &w, 0, NULL);
    if (pipe) {
        VkCommandBuffer cb = begin();
        vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &set, 0, NULL);
        vkCmdDispatch(cb, 4, 1, 1);
        check(finish(cb) == VK_SUCCESS, "a compute dispatch runs");
        int right = 0;
        for (uint32_t i = 0; i < 256; i++)
            right += v[i] == i * i + 7;
        printf("   compute: %d of 256 values right, v[255] = %u\n", right, v[255]);
        check(right == 256, "the compute shader wrote every value");
        vkDestroyPipeline(dev, pipe, NULL);
    }
    vkDestroyBuffer(dev, buf, NULL);
    vkFreeMemory(dev, mem, NULL);
    vkDestroyDescriptorPool(dev, dp, NULL);
    vkDestroyShaderModule(dev, cs, NULL);
    vkDestroyPipelineLayout(dev, layout, NULL);
    vkDestroyDescriptorSetLayout(dev, dsl, NULL);
}

static VkResult frames(VkSurfaceKHR surface, uint32_t w, uint32_t h, int count)
{
    VkSwapchainCreateInfoKHR ci = {.sType = VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR, .surface = surface, .minImageCount = 2,
                                   .imageFormat = VK_FORMAT_B8G8R8A8_UNORM, .imageColorSpace = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR,
                                   .imageExtent = {w, h}, .imageArrayLayers = 1,
                                   .imageUsage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                                   .imageSharingMode = VK_SHARING_MODE_EXCLUSIVE, .preTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
                                   .compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR, .presentMode = VK_PRESENT_MODE_FIFO_KHR,
                                   .clipped = VK_TRUE};
    VkSwapchainKHR chain = VK_NULL_HANDLE;
    VkResult r = vkCreateSwapchainKHR(dev, &ci, NULL, &chain);
    if (r != VK_SUCCESS)
        return r;
    VkImage images[8];
    uint32_t n = 8;
    vkGetSwapchainImagesKHR(dev, chain, &n, images);
    VkFenceCreateInfo fi = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence = VK_NULL_HANDLE;
    vkCreateFence(dev, &fi, NULL, &fence);
    for (int f = 0; f < count && (r == VK_SUCCESS || r == VK_SUBOPTIMAL_KHR); f++) {
        uint32_t index = 0;
        r = vkAcquireNextImageKHR(dev, chain, UINT64_MAX, VK_NULL_HANDLE, fence, &index);
        if (r != VK_SUCCESS && r != VK_SUBOPTIMAL_KHR)
            break;
        vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX);
        vkResetFences(dev, 1, &fence);
        VkCommandBuffer cb = begin();
        VkClearColorValue colour = {{0.2f * f, 0.5f, 1.0f - 0.2f * f, 1.0f}};
        VkImageSubresourceRange all = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        barrier(cb, images[index], VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        vkCmdClearColorImage(cb, images[index], VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &colour, 1, &all);
        barrier(cb, images[index], VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        finish(cb);
        VkPresentInfoKHR pi = {.sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, .swapchainCount = 1, .pSwapchains = &chain,
                               .pImageIndices = &index};
        r = vkQueuePresentKHR(queue, &pi);
    }
    vkDestroyFence(dev, fence, NULL);
    vkDestroySwapchainKHR(dev, chain, NULL);
    return r;
}

static void wsi(void)
{
    VkHeadlessSurfaceCreateInfoEXT hi = {.sType = VK_STRUCTURE_TYPE_HEADLESS_SURFACE_CREATE_INFO_EXT};
    VkSurfaceKHR surface = VK_NULL_HANDLE;
    VkSurfaceCapabilitiesKHR caps;
    VkBool32 ok = VK_FALSE;
    check(vkCreateHeadlessSurfaceEXT(inst, &hi, NULL, &surface) == VK_SUCCESS, "a headless surface");
    vkGetPhysicalDeviceSurfaceSupportKHR(gpu, family, surface, &ok);
    check(ok, "the queue can present to the headless surface");
    check(frames(surface, W, H, 3) == VK_SUCCESS, "a headless swapchain clears and presents 3 frames");
    vkDestroySurfaceKHR(inst, surface, NULL);

    struct bramble_vk_window win = {bw_open("vk-test", 96, 48), 96, 48};
    int windowed = win.id > 0;
    if (!windowed) {
        printf("   no window system here (%d), so the Bramble surface presents to a window that is not ours\n", win.id);
        win.id = 0x7fff;
    }
    surface = VK_NULL_HANDLE;
    check(bramble_vk_create_surface(inst, &win, NULL, &surface) == VK_SUCCESS, "a Bramble window surface");
    vkGetPhysicalDeviceSurfaceCapabilitiesKHR(gpu, surface, &caps);
    printf("   window surface: %ux%u, at least %u images\n", caps.currentExtent.width, caps.currentExtent.height, caps.minImageCount);
    check(caps.currentExtent.width == 96 && caps.currentExtent.height == 48, "the surface reports the window size");
    VkSurfaceFormatKHR formats[16];
    uint32_t n = 16, bgra = 0;
    vkGetPhysicalDeviceSurfaceFormatsKHR(gpu, surface, &n, formats);
    for (uint32_t i = 0; i < n; i++)
        bgra += formats[i].format == VK_FORMAT_B8G8R8A8_UNORM || formats[i].format == VK_FORMAT_B8G8R8A8_SRGB;
    check(n > 0 && bgra == n, "the window surface offers only BGRA formats");
    VkResult r = frames(surface, 96, 48, 3);
    if (windowed) {
        check(r == VK_SUCCESS, "3 frames presented to the Bramble window");
        win.width = 120;
        vkGetPhysicalDeviceSurfaceCapabilitiesKHR(gpu, surface, &caps);
        check(caps.currentExtent.width == 120, "a resized window changes the surface size");
        check(frames(surface, 96, 48, 1) == VK_SUBOPTIMAL_KHR, "presenting the old size after a resize reports VK_SUBOPTIMAL_KHR");
        bw_close(win.id);
    } else {
        check(r == VK_ERROR_SURFACE_LOST_KHR, "presenting to a window that is not ours reports VK_ERROR_SURFACE_LOST_KHR");
    }
    vkDestroySurfaceKHR(inst, surface, NULL);
}

int main(void)
{
    double t0 = now();
    printf("   %ld cores online\n", sysconf(_SC_NPROCESSORS_ONLN));
    if (setup()) {
        draw();
        compute();
        wsi();
        vkDestroyCommandPool(dev, pool, NULL);
        vkDestroyDevice(dev, NULL);
    }
    if (inst)
        vkDestroyInstance(inst, NULL);
    printf("vk test took %.1f s\n", now() - t0);
    puts(bad ? "vk test: FAILED" : "vk test: all ok");
    return bad != 0;
}
