#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <future>
#include <locale>
#include <mutex>
#include <sstream>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

std::string gexc_throw(int n);

static int failures;

static void report(bool ok, const std::string &what)
{
    std::printf("%s c++: %s\n", ok ? "ok" : "BAD", what.c_str());
    std::fflush(stdout);
    if (!ok)
        failures++;
}

struct Counted {
    static std::atomic<int> alive;
    static std::atomic<int> made;
    Counted()
    {
        alive++;
        made++;
    }
    ~Counted() { alive--; }
};
std::atomic<int> Counted::alive;
std::atomic<int> Counted::made;

static thread_local Counted per_thread;
static std::atomic<int> destroyed;

struct Guard {
    ~Guard() { destroyed++; }
};

static int deep(int n)
{
    Guard g;
    if (n == 0)
        throw std::logic_error("deep");
    return deep(n - 1) + 1;
}

int main()
{
    std::string got;
    try {
        gexc_throw(3);
    } catch (const std::runtime_error &e) {
        got = e.what();
    }
    report(got == "from libgexc 3", "an exception thrown in a shared library is caught in the program (" + got + ")");
    try {
        deep(20);
    } catch (const std::logic_error &) {
    }
    report(destroyed == 21, "unwinding through 21 frames runs every destructor (" + std::to_string(destroyed.load()) + ")");
    std::atomic<int> caught{0};
    std::vector<std::thread> pool;
    for (int i = 0; i < 8; i++)
        pool.emplace_back([&caught, i] {
            (void)per_thread;
            try {
                gexc_throw(i + 1);
            } catch (const std::exception &e) {
                if (std::string(e.what()) == "from libgexc " + std::to_string(i + 1))
                    caught++;
            }
        });
    for (auto &t : pool)
        t.join();
    report(caught == 8, "8 std::threads each throw and catch their own exception (" + std::to_string(caught.load()) + ")");
    report(Counted::made == 8 && Counted::alive == 0, "8 thread_local objects were made and destroyed when their threads ended (" + std::to_string(Counted::made.load()) + " made, " + std::to_string(Counted::alive.load()) + " alive)");
    auto f = std::async(std::launch::async, [] { return gexc_throw(5); });
    try {
        f.get();
        report(false, "std::async carries the exception back");
    } catch (const std::runtime_error &e) {
        report(std::string(e.what()) == "from libgexc 5", "std::async carries the exception back to the caller");
    }
    std::mutex m;
    int shared = 0;
    std::vector<std::thread> adders;
    for (int i = 0; i < 4; i++)
        adders.emplace_back([&] {
            for (int k = 0; k < 10000; k++) {
                std::lock_guard<std::mutex> l(m);
                shared++;
            }
        });
    for (auto &t : adders)
        t.join();
    report(shared == 40000, "std::mutex across 4 threads (" + std::to_string(shared) + ")");
    try {
        std::locale loc("en_US.UTF-8");
        std::ostringstream os;
        os.imbue(loc);
        os << 1234567;
        report(os.str() == "1,234,567", "std::locale(\"en_US.UTF-8\") groups digits (" + os.str() + ")");
    } catch (const std::exception &e) {
        report(false, std::string("std::locale threw ") + e.what());
    }
    std::printf("gexcept: %d failed\n", failures);
    return failures ? 1 : 0;
}
