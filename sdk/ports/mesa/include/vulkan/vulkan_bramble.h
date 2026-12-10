#ifndef VULKAN_BRAMBLE_H_
#define VULKAN_BRAMBLE_H_

#include <vulkan/vulkan_core.h>

#ifdef __cplusplus
extern "C" {
#endif

#define VK_STRUCTURE_TYPE_BRAMBLE_SURFACE_CREATE_INFO ((VkStructureType)1112689986)

struct bramble_vk_window {
    int id;
    int width;
    int height;
};

typedef struct VkBrambleSurfaceCreateInfo {
    VkStructureType sType;
    const void *pNext;
    struct bramble_vk_window *window;
} VkBrambleSurfaceCreateInfo;

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vk_icdGetInstanceProcAddr(VkInstance instance, const char *pName);

#ifndef VK_NO_PROTOTYPES
static inline VkResult bramble_vk_create_surface(VkInstance instance, struct bramble_vk_window *window,
                                                 const VkAllocationCallbacks *allocator, VkSurfaceKHR *surface)
{
    VkBrambleSurfaceCreateInfo bramble = {VK_STRUCTURE_TYPE_BRAMBLE_SURFACE_CREATE_INFO, NULL, window};
    VkHeadlessSurfaceCreateInfoEXT info = {VK_STRUCTURE_TYPE_HEADLESS_SURFACE_CREATE_INFO_EXT, &bramble, 0};
    return vkCreateHeadlessSurfaceEXT(instance, &info, allocator, surface);
}
#endif

#ifdef __cplusplus
}
#endif

#endif
