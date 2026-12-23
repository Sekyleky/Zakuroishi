package io.github.zakuro.android;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.*;
import java.util.concurrent.atomic.*;

public class DeviceCompilerCheck {
    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    private static void await(CountDownLatch latch) throws IOException {
        try {
            if (!latch.await(5, TimeUnit.SECONDS)) throw new IOException("Timed out");
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new IOException(e);
        }
    }

    public static void main(String[] args) throws Exception {
        check(DeviceCompiler.workerCount(1, false) == 1);
        check(DeviceCompiler.workerCount(4, false) == 2);
        check(DeviceCompiler.workerCount(16, false) == 3);
        check(DeviceCompiler.workerCount(16, true) == 1);
        check(DeviceCompiler.weakWorkers(3, 12L << 30) == 2 && DeviceCompiler.weakWorkers(3, 4L << 30) == 1);
        check(DeviceCompiler.weakWorkers(1, 8L << 30) == 1 && DeviceCompiler.weakWorkers(3, 0) == 2);
        // the progress pill after Cancel: the last count must not stay up
        check(DeviceCompiler.pill("Compiling game code \u00b7 3 of 9", false).endsWith("3 of 9"));
        check(DeviceCompiler.pill("Compiling game code \u00b7 3 of 9", true).equals("Cancelling build\u2026"));
        // normal mode: one step, the command of before. low-performance mode: its target and flags, assembly in two steps
        check(String.join(" ", DeviceCompiler.compileSteps(false, "code000.c", 4).get(0)).equals("--target=aarch64-linux-gnu -O2 -ffp-contract=off"
                + " -fno-math-errno -ffreestanding -nostdlibinc -isystem include -I. -fPIC -fvisibility=hidden -w -c code000.c -o 4.o"));
        List<String[]> assembly = DeviceCompiler.compileSteps(true, "a64_000.S", 4);
        check(assembly.size() == 2 && String.join(" ", assembly.get(0)).endsWith("-DRECOMP_FASTMEM -E -P a64_000.S -o 4.s"));
        check(String.join(" ", assembly.get(1)).startsWith("--target=aarch64-linux-android30 ") && String.join(" ", assembly.get(1)).endsWith("-c 4.s -o 4.o"));
        check(DeviceCompiler.compileSteps(true, "hand/x.c", 0).size() == 1);
        // specs in, weak or not out: vulkan13, lowRam, total RAM, cores, top kHz, performance class
        long gib = 1L << 30;
        Object[][] devices = {
            {"Snapdragon 8 Gen 2 handheld", true, false, 11 * gib, 8, 3_360_000L, 33, false},
            {"same, no performance class", true, false, 11 * gib, 8, 3_360_000L, 0, false},
            {"6 GB, A76-class", true, false, 11 * gib / 2, 8, 2_400_000L, 0, false},
            {"no Vulkan 1.3", false, false, 11 * gib, 8, 3_360_000L, 34, true},
            {"low-RAM device", true, true, 11 * gib, 8, 3_360_000L, 34, true},
            {"4 GB", true, false, 37 * gib / 10, 8, 2_400_000L, 0, true},
            {"quad core", true, false, 8 * gib, 4, 2_400_000L, 0, true},
            {"slow cores", true, false, 6 * gib, 8, 2_000_000L, 0, true},
            {"good class outweighs speed", true, false, 6 * gib, 8, 2_000_000L, 31, false},
            {"nothing readable", true, false, 0L, 0, 0L, 0, false},
        };
        for (boolean[] c : new boolean[][]{{true, false, true}, {true, true, true}, {false, true, true}, {false, false, false}})
            if (DeviceSpecs.normalAllowed(c[0], c[1]) != c[2]) throw new AssertionError("The normal mode needs Vulkan 1.3 or an imported driver");
        if (DeviceSpecs.slow(false, 8L << 30, 8, 3_000_000, 0) || !DeviceSpecs.slow(false, 3L << 30, 8, 3_000_000, 0))
            throw new AssertionError("A fast device without Vulkan 1.3 is not a slow one");
        java.io.File qa = java.nio.file.Files.createTempDirectory("qa-switches").toFile(), mark = new java.io.File(qa, "qa-no-vulkan13");
        int debuggable = android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE;
        if (DeviceSpecs.forced(debuggable, qa, mark.getName()) || !mark.createNewFile() || !DeviceSpecs.forced(debuggable, qa, mark.getName())
                || DeviceSpecs.forced(0, qa, mark.getName()) || !mark.delete() || !qa.delete())
            throw new AssertionError("The QA switches work in debuggable builds only, and only while their file is there");
        if (!DeviceCompiler.said(DeviceCompiler.exited(1, "0.s:2:2: error: fixup value out of range")).equals("0.s:2:2: error: fixup value out of range"))
            throw new AssertionError("The assembler's lines must reach farBranches without the exit status");
        for (Object[] d : devices)
            if (DeviceSpecs.weak((Boolean) d[1], (Boolean) d[2], (Long) d[3], (Integer) d[4], (Long) d[5], (Integer) d[6]) != (Boolean) d[7])
                throw new AssertionError((String) d[0]);
        AtomicInteger active = new AtomicInteger(), peak = new AtomicInteger();
        AtomicIntegerArray visits = new AtomicIntegerArray(8);
        CountDownLatch pair = new CountDownLatch(2);
        List<Integer> progress = new ArrayList<>();
        Thread caller = Thread.currentThread();
        DeviceCompiler.schedule(8, 2, i -> {
            visits.incrementAndGet(i);
            int n = active.incrementAndGet();
            peak.accumulateAndGet(n, Math::max);
            try {
                pair.countDown();
                await(pair);
            } finally { active.decrementAndGet(); }
        }, n -> {
            check(Thread.currentThread() == caller);
            progress.add(n);
        });
        check(peak.get() == 2 && active.get() == 0 && progress.size() == 8);
        for (int i = 0; i < 8; i++) check(visits.get(i) == 1 && progress.get(i) == i + 1);

        CountDownLatch started = new CountDownLatch(2), failed = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1), returned = new CountDownLatch(1);
        AtomicBoolean sawFailure = new AtomicBoolean();
        Thread build = new Thread(() -> {
            try {
                DeviceCompiler.schedule(2, 2, i -> {
                    started.countDown();
                    await(started);
                    if (i == 0) { failed.countDown(); throw new IOException("Expected"); }
                    await(release);
                }, n -> {});
            } catch (IOException expected) { sawFailure.set(true); }
            finally { returned.countDown(); }
        });
        build.start();
        try {
            await(failed);
            check(!returned.await(100, TimeUnit.MILLISECONDS));
        } finally { release.countDown(); }
        await(returned);
        build.join();
        check(sawFailure.get());
        System.out.println("Device compiler scheduler checks passed");
    }
}
