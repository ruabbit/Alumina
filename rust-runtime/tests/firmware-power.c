/* Runs after dyld has bound the firmware frameworks. POWER and ORIGINAL are
 * resolved from the manifest for the exact shared cache under test. */
#include <stdint.h>
typedef uint32_t Limb;
typedef void (*Power)(Limb *, Limb *, const Limb *, const Limb *);
static Limb next(Limb *s) {
    *s ^= *s << 13; *s ^= *s >> 17; *s ^= *s << 5; return *s;
}
static int verify(void) {
    Limb seed = 0x91dc268f;
    void *(*load)(const char *, int) = (void *)0x32797579;
    if (!load("/System/Library/Frameworks/Security.framework/Security", 2)) return 101;
    for (unsigned n = 1; n <= 64; n *= 2) {
        for (unsigned vector = 0; vector < 5; ++vector) {
            Limb zp[132], base[64], exponent[64], expected[64], actual[64];
            zp[0] = n;
            for (unsigned j = 0; j < n; ++j) zp[2+j] = next(&seed);
            zp[2] |= 1; zp[n+1] |= 0x80000000;
            ((void (*)(Limb *))0x34c664b1)(zp);
            if (zp[1] != REDUCER) return 102;
            for (unsigned j = 0; j < n; ++j) {
                base[j] = vector == 1 ? zp[2+j] : vector == 2 ? ~0u : next(&seed);
                exponent[j] = vector == 0 ? 0 : next(&seed);
                actual[j] = base[j]; expected[j] = base[j];
            }
            ((Power)ORIGINAL)(zp, expected, vector == 4 ? expected : base, exponent);
            ((Power)POWER)(zp, actual, vector == 4 ? actual : base, exponent);
            for (unsigned j = 0; j < n; ++j) if (actual[j] != expected[j]) return 10+n+vector;
        }
    }
    return 0;
}
__attribute__((section(".entry"))) void start(void) {
    register uint32_t rc asm("r0") = verify();
    register uint32_t call asm("r12") = 1;
    asm volatile("svc #0x80" : "+r"(rc) : "r"(call) : "memory", "cc");
}
