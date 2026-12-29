package io.github.zakuro.android;

import android.app.ActivityManager;
import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES20;
import android.os.Build;
import java.io.File;
import java.nio.file.Files;

final class DeviceSpecs {
    static final long MIN_RAM = 5L << 30;
    static final int MIN_CORES = 6;
    static final long MIN_TOP_KHZ = 2_100_000;
    static final int GOOD_PERFORMANCE_CLASS = 31;
    static final int VULKAN = 0x00403000;

    static final String[] TWO_TIMES_GPUS = {"Adreno (TM) 740"};
    static String gpu;

    static int automaticResolution(String gpu) {
        for (String name : TWO_TIMES_GPUS) {
            int at = gpu.indexOf(name), end = at + name.length();
            if (at >= 0 && (end == gpu.length() || !Character.isDigit(gpu.charAt(end)))) return 2;
        }
        return 1;
    }

    static String gpu() {
        if (gpu == null) gpu = readGpu();
        return gpu;
    }

    private static String readGpu() {
        try {
            EGLDisplay display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
            int[] version = new int[2], count = new int[1];
            EGLConfig[] configs = new EGLConfig[1];
            if (!EGL14.eglInitialize(display, version, 0, version, 1) || !EGL14.eglChooseConfig(display,
                    new int[]{EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT, EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT, EGL14.EGL_NONE},
                    0, configs, 0, 1, count, 0) || count[0] == 0) return "";
            EGLContext context = EGL14.eglCreateContext(display, configs[0], EGL14.EGL_NO_CONTEXT, new int[]{EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
            EGLSurface surface = EGL14.eglCreatePbufferSurface(display, configs[0], new int[]{EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE}, 0);
            try {
                String name = EGL14.eglMakeCurrent(display, surface, surface, context) ? GLES20.glGetString(GLES20.GL_RENDERER) : null;
                return name == null ? "" : name;
            } finally {
                EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
                EGL14.eglDestroySurface(display, surface);
                EGL14.eglDestroyContext(display, context);
            }
        } catch (RuntimeException | LinkageError unreadable) { return ""; }
    }

    static boolean weak(boolean vulkan13, boolean lowRamDevice, long ram, int cores, long topKhz, int performanceClass) {
        return !vulkan13 || slow(lowRamDevice, ram, cores, topKhz, performanceClass);
    }

    static boolean slow(boolean lowRamDevice, long ram, int cores, long topKhz, int performanceClass) {
        if (lowRamDevice) return true;
        if (performanceClass >= GOOD_PERFORMANCE_CLASS) return false;
        return ram > 0 && ram < MIN_RAM || cores > 0 && cores < MIN_CORES || topKhz > 0 && topKhz < MIN_TOP_KHZ;
    }

    static boolean weak(Context context) {
        return !vulkan(context) || slow(context);
    }

    static boolean slow(Context context) {
        if (forced(context, "qa-weak")) return true;
        ActivityManager manager = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
        return slow(manager != null && manager.isLowRamDevice(), ram(context), Runtime.getRuntime().availableProcessors(),
                topKhz(), Build.VERSION.SDK_INT >= 31 ? Build.VERSION.MEDIA_PERFORMANCE_CLASS : 0);
    }

    static boolean normalAllowed(boolean vulkan13, boolean customDriver) { return vulkan13 || customDriver; }

    static boolean adreno() {
        return "qcom".equals(Build.HARDWARE) || Build.VERSION.SDK_INT >= 31 && ("QTI".equals(Build.SOC_MANUFACTURER) || "Qualcomm".equals(Build.SOC_MANUFACTURER));
    }

    static boolean forced(int appFlags, File filesDir, String name) {
        return (appFlags & ApplicationInfo.FLAG_DEBUGGABLE) != 0 && new File(filesDir, name).exists();
    }
    private static boolean forced(Context context, String name) { return forced(context.getApplicationInfo().flags, context.getFilesDir(), name); }

    static boolean vulkan(Context context) {
        return !forced(context, "qa-no-vulkan13") && context.getPackageManager().hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_VERSION, VULKAN);
    }

    static long ram(Context context) {
        ActivityManager manager = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
        if (manager == null) return 0;
        ActivityManager.MemoryInfo memory = new ActivityManager.MemoryInfo();
        manager.getMemoryInfo(memory);
        return memory.totalMem;
    }

    private static long topKhz() {
        long top = 0;
        File[] cpus = new File("/sys/devices/system/cpu").listFiles();
        if (cpus != null) for (File cpu : cpus) if (cpu.getName().matches("cpu\\d+")) try {
            top = Math.max(top, Long.parseLong(new String(Files.readAllBytes(new File(cpu, "cpufreq/cpuinfo_max_freq").toPath())).trim()));
        } catch (java.io.IOException | NumberFormatException unreadable) { }
        return top;
    }

    static boolean freshInstall(Context context) {
        try {
            PackageInfo info = context.getPackageManager().getPackageInfo(context.getPackageName(), 0);
            return info.firstInstallTime == info.lastUpdateTime && GameImport.importedIds(context.getFilesDir()).isEmpty()
                    && GameSettings.preferences(context).getAll().keySet().stream().allMatch(GameSettings.MIGRATED::equals);
        } catch (PackageManager.NameNotFoundException | RuntimeException unknown) { return false; }
    }
}
