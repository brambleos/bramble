#include <stdexcept>
#include <string>

std::string gexc_throw(int n)
{
    if (n > 0)
        throw std::runtime_error("from libgexc " + std::to_string(n));
    return "no throw";
}
