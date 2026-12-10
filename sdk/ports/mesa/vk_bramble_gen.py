import sys

sys.path.insert(0, sys.argv[1])

from vk_entrypoints import get_entrypoints_from_xml

EXTENSIONS = {"VK_KHR_surface", "VK_KHR_swapchain", "VK_EXT_headless_surface"}
GLOBAL = {"CreateInstance", "EnumerateInstanceExtensionProperties", "EnumerateInstanceLayerProperties", "EnumerateInstanceVersion"}


def exported(e):
    if e.guard is not None:
        return False
    return e.core_version is not None or any(x.name in EXTENSIONS for x in e.extensions)


def body(e):
    target = e.alias if e.alias else e
    args = e.call_params()
    ret = "" if e.return_type == "void" else "return "
    first = e.params[0].type if e.params else ""
    if target.name == "GetInstanceProcAddr":
        return f"    return vk_icdGetInstanceProcAddr({args});"
    if target.name in GLOBAL:
        return (f"    static PFN_vk{target.name} fn;\n"
                f"    if (!fn)\n"
                f"        fn = (PFN_vk{target.name})vk_icdGetInstanceProcAddr(VK_NULL_HANDLE, \"vk{target.name}\");\n"
                f"    {ret}fn({args});")
    if target.name in ("DestroyInstance", "DestroyDevice"):
        table = "vk_instance_from_handle(instance)->dispatch_table" if first == "VkInstance" else "vk_device_trampolines"
        return f"    if ({e.params[0].name})\n        {table}.{target.name}({args});"
    if first == "VkInstance":
        return f"    {ret}vk_instance_from_handle({e.params[0].name})->dispatch_table.{target.name}({args});"
    if first == "VkPhysicalDevice":
        return f"    {ret}vk_physical_device_trampolines.{target.name}({args});"
    if first in ("VkDevice", "VkQueue", "VkCommandBuffer"):
        return f"    {ret}vk_device_trampolines.{target.name}({args});"
    raise SystemExit(f"vk{e.name}: no way to dispatch a first parameter of type {first}")


def main():
    out = ["#include \"util/macros.h\"",
           "#include \"vk_dispatch_trampolines.h\"",
           "#include \"vk_instance.h\"",
           "",
           "PFN_vkVoidFunction VKAPI_CALL vk_icdGetInstanceProcAddr(VkInstance instance, const char *pName);",
           ""]
    count = 0
    for e in get_entrypoints_from_xml([sys.argv[2]], "false"):
        if not exported(e):
            continue
        out.append(f"PUBLIC VKAPI_ATTR {e.return_type} VKAPI_CALL vk{e.name}({e.decl_params()})")
        out.append("{")
        out.append(body(e))
        out.append("}")
        out.append("")
        count += 1
    with open(sys.argv[3], "w", encoding="utf-8") as f:
        f.write("\n".join(out))
    print(count)


if __name__ == "__main__":
    main()
