FROM docker.io/library/rust:1.95
RUN apt-get update && apt-get install -y --no-install-recommends \
        libegl1 libgles2 libegl-mesa0 libgl1-mesa-dri libgbm1 libvulkan1 mesa-vulkan-drivers \
        llvm lld spirv-tools gcc-aarch64-linux-gnu libc6-dev-arm64-cross qemu-user-static \
    && rm -rf /var/lib/apt/lists/*
ENV EGL_PLATFORM=surfaceless LIBGL_ALWAYS_SOFTWARE=1 ZAKURO_TESTS_SKIP_NOTHING=1
