#include "overrides.h"

RECOMP_OVERRIDE(0x0010064D) {
    uint32_t array = ctx->r[0], constructor = ctx->r[1], size = ctx->r[2], count = ctx->r[3];
    if (mem_read32(ctx, 0x0010064C) != 0xB081B5FFu || mem_read32(ctx, 0x0011BD1C) != 0xE12FFF1Eu || mem_read32(ctx, 0x0011BD20) != 0xED9F0A04u) {
        CALL(RECOMP_ORIGINAL(0x0010064D));
        return;
    }
    if (constructor == 0x0011BD20) {
        uint32_t value = mem_read32(ctx, 0x0011BD38);
        for (uint32_t at = array; count; count--, at += size) {
            mem_write32(ctx, at, value);
            mem_write32(ctx, at + 4, value);
            mem_write32(ctx, at + 8, value);
            mem_write32(ctx, at + 12, value);
        }
        ctx->vfp[0] = value;
    } else if (constructor != 0x0011BD1C) {
        CALL(RECOMP_ORIGINAL(0x0010064D));
        return;
    }
    ctx->r[0] = array;
    RETURN_TO(ctx->r[14]);
}
