package io.github.zakuro.android;

import android.content.Context;
import android.app.ActivityManager;
import java.io.*;
import java.nio.file.Files;
import java.nio.charset.StandardCharsets;
import java.security.*;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.*;
import java.util.function.Consumer;

/** Builds into an unpublished staging directory. GameImport validates the result before use. */
final class DeviceCompiler {
    private static final String ASSET = "llvm-18.1.8-android.tar.zst";
    private static final String SHA256 = "4231acf7da2a290502cf2296f16fb27bb45531be0f692c9a91536a595b6b0116";

    static synchronized void clearScratch(Context context) throws IOException {
        for (boolean low : new boolean[]{false, true}) {
            File work = workspace(context, low);
            GameImport.remove(work);
            if (work.exists()) throw new IOException("Cannot clear the previous compiler workspace.");
        }
    }

    private static File workspace(Context context, boolean low) {
        return new File(context.getCacheDir(), low ? "native-build-low" : "native-build");
    }

    /** low builds low-performance mode's game code, as tools/build-low-title.ps1 does on a PC. */
    static synchronized boolean build(Context context, File rom, File output, GameSettings settings, boolean modsOnly, Consumer<String> progress) throws IOException {
        clearScratch(context);
        boolean weak = DeviceSpecs.slow(context);
        boolean low = settings.flag("low_power");
        String mods = settings.modsToBuild(weak);
        if (modsOnly && mods.isEmpty()) throw new IOException("Choose built-in mods and enable native mod code in normal mode first.");
        File work = workspace(context, low);
        Files.createDirectory(work.toPath());
        try {
            progress.accept("Preparing the compiler…");
            File archive = new File(work, "llvm.tar.zst");
            MessageDigest hash = MessageDigest.getInstance("SHA-256");
            try (InputStream input = new DigestInputStream(context.getAssets().open(ASSET), hash)) {
                Files.copy(input, archive.toPath());
            }
            if (!String.format(java.util.Locale.ROOT, "%064x", new java.math.BigInteger(1, hash.digest())).equals(SHA256)) throw new IOException("The bundled compiler failed verification.");
            System.loadLibrary("zakuro_android");
            unpack(work.getAbsolutePath());
            if (!modsOnly) {
                progress.accept("Translating game code…");
                if (low) System.loadLibrary("zakuro_lowpower");
                String[] sources = low ? generateLow(rom.getAbsolutePath(), work.getAbsolutePath())
                                       : generate(rom.getAbsolutePath(), work.getAbsolutePath());
                compileSources(context, work, sources, low, weak, progress);
                link(work, output, weak, progress);
            }
            if (mods.isEmpty()) return false;
            try {
                progress.accept("Translating built-in mods…");
                String[] sources = generateMods(rom.getAbsolutePath(), work.getAbsolutePath(), mods, context.getAssets());
                if (sources.length == 0) throw new IOException("No compilable mod code for this game revision.");
                compileSources(context, work, sources, false, weak, progress);
                File library = new File(work, "mods.so");
                link(work, library, weak, progress);
                if (!GameImport.arm64(library)) throw new IOException("Invalid mod library.");
                try (FileOutputStream out = new FileOutputStream(library, true)) { out.getFD().sync(); }
                if (!library.setReadOnly()) throw new IOException("Cannot secure mod code.");
                Files.move(library.toPath(), new File(output.getParentFile(), "mods.so").toPath());
                return true;
            } catch (IOException e) {
                if (modsOnly || Thread.currentThread().isInterrupted()) throw e;
                progress.accept("Mod build skipped. Using the interpreter for changed code.");
                return false;
            }
        } catch (NoSuchAlgorithmException | UnsatisfiedLinkError e) {
            throw new IOException("The native compiler is unavailable.", e);
        } finally {
            GameImport.remove(work);
        }
    }

    private static void link(File work, File output, boolean weak, Consumer<String> progress) throws IOException {
        progress.accept("Linking native code…");
        ArrayList<String> link = new ArrayList<>();
        Collections.addAll(link, "-shared", "--no-undefined", "--eh-frame-hdr", "-z",
            "max-page-size=16384", "@objects.rsp", "-o", output.getAbsolutePath());
        if (weak) link.add("--threads=1");
        run(work, "ld.lld", link.toArray(new String[0]));
    }

    private static void compileSources(Context context, File work, String[] sources, boolean low, boolean weak, Consumer<String> progress) throws IOException {
        ActivityManager.MemoryInfo memory = new ActivityManager.MemoryInfo();
        ActivityManager manager = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
        if (manager != null) manager.getMemoryInfo(memory);
        int workers = workerCount(Runtime.getRuntime().availableProcessors(),
            manager == null || memory.lowMemory || memory.availMem < memory.threshold + (1536L << 20));
        if (weak) workers = weakWorkers(workers, DeviceSpecs.ram(context));
        schedule(sources.length, workers, i -> {
            compile(work, sources[i], i, low);
            Files.delete(new File(work, sources[i]).toPath());
        }, done -> progress.accept("Compiling game code · " + done + " of " + sources.length));
        try (BufferedWriter objects = Files.newBufferedWriter(new File(work, "objects.rsp").toPath())) {
            for (int i = 0; i < sources.length; i++) objects.write(i + ".o\n");
        }
    }

    /** One source into its object i.o, in steps of one clang job each: its driver cannot start programs of its own here. */
    static List<String[]> compileSteps(boolean low, String source, int i) {
        ArrayList<String> flags = new ArrayList<>();
        // low-performance mode: the target and flags of Pocket Native's compile.rs, with memory reached through its view
        Collections.addAll(flags, "--target=" + (low ? "aarch64-linux-android30" : "aarch64-linux-gnu"), "-O2", "-ffp-contract=off",
            "-fno-math-errno", "-ffreestanding", "-nostdlibinc", "-isystem", "include", "-I.", "-fPIC", "-fvisibility=hidden", "-w");
        if (low) Collections.addAll(flags, "-fno-stack-protector", "-mno-outline-atomics", "-DRECOMP_FASTMEM");
        ArrayList<String[]> steps = new ArrayList<>();
        if (source.endsWith(".S")) {
            steps.add(step(flags, "-E", "-P", source, "-o", i + ".s"));
            steps.add(step(flags, "-c", i + ".s", "-o", i + ".o"));
        } else steps.add(step(flags, "-c", source, "-o", i + ".o"));
        return steps;
    }

    private static String[] step(List<String> flags, String... more) {
        ArrayList<String> step = new ArrayList<>(flags);
        Collections.addAll(step, more);
        return step.toArray(new String[0]);
    }

    private static void compile(File work, String source, int i, boolean low) throws IOException {
        List<String[]> steps = compileSteps(low, source, i);
        for (int n = 0; n < steps.size(); n++) {
            String failed = attempt(work, "clang", steps.get(n));
            if (failed == null) continue;
            // As compile.rs does: a conditional branch out of reach goes over a plain one, from the assembly.
            if (!low || !failed.contains("fixup value out of range")) throw failure("clang", failed);
            if (!source.endsWith(".S")) {
                String[] assembly = steps.get(n).clone();
                assembly[assembly.length - 4] = "-S";
                assembly[assembly.length - 1] = i + ".s";
                run(work, "clang", assembly);
                String[] again = steps.get(n).clone();
                again[again.length - 3] = i + ".s";
                steps = Collections.singletonList(again);
                n = 0;
            }
            String[] assemble = steps.get(n);
            for (int round = 0; failed != null; round++) {
                if (round == 8 || !farBranches(new File(work, i + ".s").getAbsolutePath(), i + ".s", said(failed), round)) throw failure("clang", failed);
                failed = attempt(work, "clang", assemble);
            }
        }
        if (low) Files.deleteIfExists(new File(work, i + ".s").toPath());
    }

    /** The build's progress line: once Cancel is chosen the last count must not stay up while the running step ends. */
    static String pill(String message, boolean cancelling) { return cancelling ? "Cancelling build…" : message; }

    static int weakWorkers(int workers, long ram) {
        return ram > 0 && ram < DeviceSpecs.MIN_RAM ? 1 : Math.min(2, workers);
    }

    interface CompileTask { void run(int index) throws IOException; }

    static int workerCount(int cpus, boolean lowMemory) {
        return lowMemory ? 1 : Math.max(1, Math.min(3, cpus / 2));
    }

    static void schedule(int count, int workers, CompileTask task, java.util.function.IntConsumer progress) throws IOException {
        ExecutorService pool = Executors.newFixedThreadPool(workers);
        CompletionService<Void> completed = new ExecutorCompletionService<>(pool);
        boolean interrupted = false;
        try {
            int next = 0, done = 0;
            while (done < count) {
                while (next < count && next - done < workers) {
                    final int i = next++;
                    completed.submit(() -> {
                        task.run(i);
                        return null;
                    });
                }
                completed.take().get();
                progress.accept(++done);
            }
        } catch (InterruptedException e) {
            interrupted = true;
            throw new IOException("Build interrupted", e);
        } catch (ExecutionException e) {
            throw new IOException("Compilation failed", e.getCause());
        } finally {
            // Scratch must remain until every started compiler has exited.
            pool.shutdown();
            while (!pool.isTerminated()) {
                try { pool.awaitTermination(1, TimeUnit.DAYS); }
                catch (InterruptedException e) { interrupted = true; }
            }
            if (interrupted) Thread.currentThread().interrupt();
        }
    }

    // Let Android spawn the process. Forking from translated ARM code can crash
    // before exec on emulators, where the system linker itself is x86_64.
    private static void run(File work, String tool, String... args) throws IOException {
        String failed = attempt(work, tool, args);
        if (failed != null) throw failure(tool, failed);
    }

    private static IOException failure(String tool, String output) {
        return new IOException(tool + " failed " + output.substring(0, Math.min(400, output.length())).trim());
    }

    /** Null on success, else the exit status and what the tool said, bounded. */
    private static String attempt(File work, String tool, String... args) throws IOException {
        ArrayList<String> command = new ArrayList<>();
        File bridge = new File("/system/bin/arm64/linker64");
        command.add(bridge.isFile() ? bridge.getPath() : "/system/bin/linker64");
        command.add(new File(work, "bin/" + tool).getAbsolutePath());
        Collections.addAll(command, args);
        ProcessBuilder builder = new ProcessBuilder(command).directory(work).redirectErrorStream(true);
        builder.environment().put("TMPDIR", work.getAbsolutePath());
        Process process = builder.start();
        try (InputStream stream = process.getInputStream()) {
            process.getOutputStream().close();
            String said = output(stream, 1 << 18); // every out-of-reach branch is a line
            int status = process.waitFor();
            return status == 0 ? null : exited(status, said);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new IOException("Build interrupted", e);
        } finally {
            if (process.isAlive()) process.destroyForcibly();
        }
    }

    static String exited(int status, String said) { return "(" + status + "): " + said; }
    /** The tool's own lines again: farBranches reads each from its start. */
    static String said(String failed) { return failed.substring(failed.indexOf("): ") + 3); }

    static String diagnostics(InputStream stream) throws IOException {
        String text = output(stream, 1600);
        return text.substring(0, Math.min(400, text.length())).trim();
    }

    private static String output(InputStream stream, int limit) throws IOException {
        byte[] prefix = GameImport.readUpTo(stream, limit);
        byte[] discard = new byte[8192];
        while (stream.read(discard) != -1) { /* drain without retaining unbounded output */ }
        return new String(prefix, StandardCharsets.UTF_8);
    }

    private static native void unpack(String work) throws IOException;
    private static native String[] generate(String rom, String work) throws IOException;
    private static native String[] generateMods(String rom, String work, String selected, android.content.res.AssetManager assets) throws IOException;
    /** generateLow and farBranches are in libzakuro_lowpower.so. */
    private static native String[] generateLow(String rom, String work) throws IOException;
    private static native boolean farBranches(String assembly, String named, String errors, int round);
}
