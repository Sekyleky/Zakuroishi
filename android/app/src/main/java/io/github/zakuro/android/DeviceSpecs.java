package io.github.zakuro.android;

import android.app.ActivityManager;
import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.os.Build;
import java.io.File;
import java.nio.file.Files;

/** Whether this device is too weak for the normal setup, from what Android reports. Nothing is stored or sent. */
final class DeviceSpecs {
    // Estimates until tried on real weak hardware. A 6 GB device reports about 5.5 GiB, a 4 GB one about 3.7.
    static final long MIN_RAM = 5L << 30;
    static final int MIN_CORES = 6;
    static final long MIN_TOP_KHZ = 2_100_000;
    /** Android's media performance class is only a positive hint: many handhelds report 0. */
    static final int GOOD_PERFORMANCE_CLASS = 31;
    /** Vulkan 1.3, which the normal mode needs. */
    static final int VULKAN = 0x00403000;

    /** Zero means the value could not be read, which alone never makes a device weak. */
    static boolean weak(boolean vulkan13, boolean lowRamDevice, long ram, int cores, long topKhz, int performanceClass) {
        return !vulkan13 || slow(lowRamDevice, ram, cores, topKhz, performanceClass);
    }

    /** The hardware alone: a fast device without Vulkan 1.3 lacks a driver, and keeps the low engine's full profile. */
    static boolean slow(boolean lowRamDevice, long ram, int cores, long topKhz, int performanceClass) {
        if (lowRamDevice) return true;
        if (performanceClass >= GOOD_PERFORMANCE_CLASS) return false;
        return ram > 0 && ram < MIN_RAM || cores > 0 && cores < MIN_CORES || topKhz > 0 && topKhz < MIN_TOP_KHZ;
    }

    /** Whether to offer the low-performance setup: a slow device, or one the normal mode cannot run on without a driver. */
    static boolean weak(Context context) {
        return !vulkan(context) || slow(context);
    }

    static boolean slow(Context context) {
        if (forced(context, "qa-weak")) return true;
        ActivityManager manager = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
        return slow(manager != null && manager.isLowRamDevice(), ram(context), Runtime.getRuntime().availableProcessors(),
                topKhz(), Build.VERSION.SDK_INT >= 31 ? Build.VERSION.MEDIA_PERFORMANCE_CLASS : 0);
    }

    /** An imported driver can give the normal mode the Vulkan 1.3 the device's own lacks. */
    static boolean normalAllowed(boolean vulkan13, boolean customDriver) { return vulkan13 || customDriver; }

    /** A Qualcomm chip, whose Adreno GPU takes imported drivers. */
    static boolean adreno() {
        return "qcom".equals(Build.HARDWARE) || Build.VERSION.SDK_INT >= 31 && ("QTI".equals(Build.SOC_MANUFACTURER) || "Qualcomm".equals(Build.SOC_MANUFACTURER));
    }

    /**
     * Debuggable (QA) builds only, to try each recommendation on any device: an empty files/qa-weak makes it count as slow,
     * files/qa-no-vulkan13 as lacking Vulkan 1.3. Either, both or neither.
     */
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

    /** Never updated and nothing added or set yet: an update or an existing library is left as it is. */
    static boolean freshInstall(Context context) {
        try {
            PackageInfo info = context.getPackageManager().getPackageInfo(context.getPackageName(), 0);
            return info.firstInstallTime == info.lastUpdateTime && GameImport.importedIds(context.getFilesDir()).isEmpty()
                    && GameSettings.preferences(context).getAll().keySet().stream().allMatch(GameSettings.MIGRATED::equals);
        } catch (PackageManager.NameNotFoundException unknown) { return false; }
    }
}
