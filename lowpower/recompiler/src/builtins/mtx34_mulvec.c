/* words: EC910A0C EC926A03 EE401A06 EE423A06 EE445A06 EE401AA6 EE423AA6 EE445AA6 EE411A07 EE433A07
   EE455A07 EDC01A00 EDC03A01 EDC05A02 E12FFF1E */
#include "overrides.h"

typedef float vector __attribute__((vector_size(16)));
typedef uint32_t lanes __attribute__((vector_size(16)));

static inline vector result(uint32_t fpscr, vector value) {
#if !RECOMP_HARDWARE_FLOAT
    lanes v = (lanes)value;
    if (fpscr & FPSCR_FZ) {
        lanes tiny = (lanes)((v & 0x7F800000u) == 0);
        v = (tiny & (v & 0x80000000u)) | (~tiny & v);
    }
    if (fpscr & FPSCR_DN) {
        lanes nan = (lanes)((v & 0x7FFFFFFFu) > 0x7F800000u);
        v = (nan & 0x7FC00000u) | (~nan & v);
    }
    value = (vector)v;
#else
    (void)fpscr;
#endif
    return value;
}

RECOMP_OVERRIDE(ADDRESS) {
    uint32_t out = ctx->r[0], a = ctx->r[1], v = ctx->r[2], fpscr = *ctx->fpscr;
    if (UNLIKELY(fpscr & FPSCR_LEN)) {
        CALL(RECOMP_ORIGINAL(ADDRESS));
        return;
    }
    for (int i = 0; i < 12; i++)
        ctx->vfp[i] = mem_read32(ctx, a + 4 * i);
    for (int i = 0; i < 3; i++)
        ctx->vfp[12 + i] = mem_read32(ctx, v + 4 * i);
    float m[12], x = vfp_s(ctx, 12), y = vfp_s(ctx, 13), z = vfp_s(ctx, 14);
    for (int i = 0; i < 12; i++)
        m[i] = vfp_s(ctx, i);
    vector s = result(fpscr, (vector){m[3], m[7], m[11]} + (vector){m[0], m[4], m[8]} * x);
    s = result(fpscr, s + (vector){m[1], m[5], m[9]} * y);
    s = result(fpscr, s + (vector){m[2], m[6], m[10]} * z);
    lanes bits = (lanes)s;
    for (int i = 0; i < 3; i++) {
        ctx->vfp[4 * i + 3] = bits[i];
        mem_write32(ctx, out + 4 * i, bits[i]);
    }
    RETURN_TO(ctx->r[14]);
}
