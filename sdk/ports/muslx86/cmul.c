// Complex multiplication for the shared libc, as ISO C Annex G.5.1 describes it: the plain
// product, and when both parts come out as NaN although an operand was infinite, the infinity
// is recovered. The compiler calls these by name. They are written here and not taken from
// zig's own runtime library, because that library carries hidden copies of strlen, memcpy and
// 66 others, and one hidden copy takes the name out of libc.so's export list.
#define CMUL(name, T, copysign_, huge)                                                        \
    __attribute__((visibility("hidden"))) _Complex T name(T a, T b, T c, T d)                 \
    {                                                                                         \
        T ac = a * c, bd = b * d, ad = a * d, bc = b * c;                                     \
        T x = ac - bd, y = ad + bc;                                                           \
        if (__builtin_isnan(x) && __builtin_isnan(y)) {                                       \
            int again = 0;                                                                    \
            if (__builtin_isinf(a) || __builtin_isinf(b)) {                                   \
                a = copysign_(__builtin_isinf(a) ? 1 : 0, a);                                 \
                b = copysign_(__builtin_isinf(b) ? 1 : 0, b);                                 \
                if (__builtin_isnan(c)) c = copysign_(0, c);                                  \
                if (__builtin_isnan(d)) d = copysign_(0, d);                                  \
                again = 1;                                                                    \
            }                                                                                 \
            if (__builtin_isinf(c) || __builtin_isinf(d)) {                                   \
                c = copysign_(__builtin_isinf(c) ? 1 : 0, c);                                 \
                d = copysign_(__builtin_isinf(d) ? 1 : 0, d);                                 \
                if (__builtin_isnan(a)) a = copysign_(0, a);                                  \
                if (__builtin_isnan(b)) b = copysign_(0, b);                                  \
                again = 1;                                                                    \
            }                                                                                 \
            if (!again && (__builtin_isinf(ac) || __builtin_isinf(bd) ||                      \
                           __builtin_isinf(ad) || __builtin_isinf(bc))) {                     \
                if (__builtin_isnan(a)) a = copysign_(0, a);                                  \
                if (__builtin_isnan(b)) b = copysign_(0, b);                                  \
                if (__builtin_isnan(c)) c = copysign_(0, c);                                  \
                if (__builtin_isnan(d)) d = copysign_(0, d);                                  \
                again = 1;                                                                    \
            }                                                                                 \
            if (again) {                                                                      \
                x = huge * (a * c - b * d);                                                   \
                y = huge * (a * d + b * c);                                                   \
            }                                                                                 \
        }                                                                                     \
        _Complex T z;                                                                         \
        __real__ z = x;                                                                       \
        __imag__ z = y;                                                                       \
        return z;                                                                             \
    }

CMUL(__mulsc3, float, __builtin_copysignf, __builtin_huge_valf())
CMUL(__muldc3, double, __builtin_copysign, __builtin_huge_val())
CMUL(__mulxc3, long double, __builtin_copysignl, __builtin_huge_vall())
