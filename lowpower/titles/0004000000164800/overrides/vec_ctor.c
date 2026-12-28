#include "overrides.h"

RECOMP_OVERRIDE(0x00100051) {
    static const uint32_t fill[7] = {0xED9F0A05u, 0xEDDF0A05u, 0xED800A00u, 0xED800A01u, 0xE2801008u, 0xEC810A02u, 0xE12FFF1Eu};
    uint32_t array = ctx->r[0], constructor = ctx->r[1], size = ctx->r[2], count = ctx->r[3];
    int same = constructor && !(constructor & 3) && mem_read32(ctx, 0x00100050) == 0xB081B5FFu;
    for (int i = 0; same && i < 7; i++)
        same = mem_read32(ctx, constructor + i * 4) == fill[i];
    if (!same) {
        CALL(RECOMP_ORIGINAL(0x00100051));
        return;
    }
    uint32_t value = mem_read32(ctx, constructor + 0x1C), last = mem_read32(ctx, constructor + 0x20);
    for (uint32_t at = array, left = count; left; left--, at += size) {
        mem_write32(ctx, at, value);
        mem_write32(ctx, at + 4, value);
        mem_write32(ctx, at + 8, value);
        mem_write32(ctx, at + 12, last);
    }
    if (count) {
        ctx->vfp[0] = value;
        ctx->vfp[1] = last;
        ctx->r[1] = array + (count - 1) * size + 8;
    }
    RETURN_TO(ctx->r[14]);
}
