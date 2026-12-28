/* words: ED2D8B06 EDD11A03 EDD13A07 EDD15A0B ECB26A04 ED91AA00 EDD1AA04 EE260A0A EE660A8A EE271A0A
   EE471A8A ED91AA08 EE262A2A EE662AAA EE273A2A EE473AAA ECB28A04 EDD1AA01 EE264A0A EE664A8A
   EE275A0A EE475A8A EC926A04 ED91AA05 EE080A2A EE480AAA EE091A2A EE491AAA EDD1AA09 EE082A0A
   EE482A8A EE093A0A EE493A8A ED91AA02 EE084A2A EE484AAA EE095A2A EE495AAA EDD1AA06 EE060A0A
   EE460A8A EE071A0A EE471A8A ED91AA0A EE062A2A EE462AAA EE073A2A EE473AAA EE064A0A EE464A8A
   EE075A0A EE475A8A ECBD8B06 E1A01000 ECA10A04 EC812A08 E12FFF1E */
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

static inline float load(Context *ctx, uint32_t address) {
    union { uint32_t u; float f; } v = {mem_read32(ctx, address)};
    return v.f;
}

static inline vector row(Context *ctx, uint32_t address) {
    return (vector){load(ctx, address), load(ctx, address + 4), load(ctx, address + 8), load(ctx, address + 12)};
}

RECOMP_OVERRIDE(ADDRESS) {
    uint32_t out = ctx->r[0], a = ctx->r[1], b = ctx->r[2], fpscr = *ctx->fpscr;
    if (UNLIKELY(fpscr & FPSCR_LEN)) {
        CALL(RECOMP_ORIGINAL(ADDRESS));
        return;
    }
    vector b0 = row(ctx, b), b1 = row(ctx, b + 16), b2 = row(ctx, b + 32), m[3];
    for (int i = 0; i < 3; i++)
        m[i] = row(ctx, a + 16 * i);
    for (int i = 0; i < 3; i++) {
        vector s = result(fpscr, (vector){-0.0f, -0.0f, -0.0f, m[i][3]} + b0 * m[i][0]);
        s = result(fpscr, s + b1 * m[i][1]);
        s = result(fpscr, s + b2 * m[i][2]);
        lanes bits = (lanes)s;
        for (int j = 0; j < 4; j++) {
            mem_write32(ctx, out + 16 * i + 4 * j, bits[j]);
            ctx->vfp[4 * i + j] = bits[j];
        }
    }
    lanes last = (lanes)b2;
    for (int j = 0; j < 4; j++)
        ctx->vfp[12 + j] = last[j];
    ctx->r[1] = out + 16;
    ctx->r[2] = b + 32;
    RETURN_TO(ctx->r[14]);
}
