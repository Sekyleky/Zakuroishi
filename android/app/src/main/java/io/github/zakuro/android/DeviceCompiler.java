package io.github.zakuro.android;

import android.content.Context;
import java.io.*;
import java.nio.file.Files;
import java.security.*;
import java.util.function.Consumer;

/** Builds into an unpublished staging directory. GameImport validates the result before use. */
final class DeviceCompiler {
    private static final String ASSET = "llvm-18.1.8-android.tar.zst";
    private static final String SHA256 = "4231acf7da2a290502cf2296f16fb27bb45531be0f692c9a91536a595b6b0116";

    static synchronized void build(Context context, File rom, File output, Consumer<String> progress) throws IOException {
        File work = new File(context.getCacheDir(), "native-build");
        GameImport.remove(work);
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
            compile(rom.getAbsolutePath(), work.getAbsolutePath(), output.getAbsolutePath(), progress);
        } catch (NoSuchAlgorithmException | UnsatisfiedLinkError e) {
            throw new IOException("The native compiler is unavailable.", e);
        } finally {
            GameImport.remove(work);
        }
    }

    private static native void compile(String rom, String work, String output, Consumer<String> progress) throws IOException;
}
