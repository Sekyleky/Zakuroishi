package io.github.zakuro.android;

import android.content.*;
import android.database.Cursor;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import java.io.*;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Consumer;

/**
 * SaveExport on Android: the folder from the system picker, the setting (off until a folder is chosen) and when it runs.
 * It runs in the app's main process only. As a receiver it hears from a game's process that the game has ended.
 */
public final class SaveAutoExport extends BroadcastReceiver {
    static final String GONE = "The folder for save exports can't be opened. It may have been moved or removed, or its access was withdrawn. Choose it again in Menu > Save exports. Your saves in the app are not affected.";
    static final String FAILED = "Some saves could not be exported. The folder may be full or read-only. The app tries again after the next game. Your saves in the app are not affected.";
    private static final ExecutorService WORK = Executors.newSingleThreadExecutor();

    private static SharedPreferences prefs(Context context) { return context.getSharedPreferences("save_export", Context.MODE_MULTI_PROCESS); }
    static boolean on(Context context) { SharedPreferences prefs = prefs(context); return prefs.getBoolean("on", false) && prefs.contains("tree"); }
    static void setOn(Context context, boolean on) { prefs(context).edit().putBoolean("on", on).commit(); }
    /** The chosen folder's name, null when none is chosen. */
    static String folder(Context context) { SharedPreferences prefs = prefs(context); return prefs.contains("tree") ? prefs.getString("name", "") : null; }

    static Intent picker() {
        return new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION);
    }
    /**
     * The picker's answer. Another folder starts empty: every save is exported to it again. Asking the folder for its name may
     * take long, so that is done in the background; then done gets null, or why the folder is not used, on the main thread.
     */
    static void choose(Context caller, Uri tree, boolean turnOn, Consumer<String> done) {
        Context context = caller.getApplicationContext();
        if ((context.getPackageName() + ".saves").equals(tree.getAuthority())) { done.accept("This is the app's own saves folder. Choose a folder outside the app."); return; }
        new Thread(() -> {
            String problem = null;
            try { use(context, tree, turnOn); }
            catch (IOException | RuntimeException e) { problem = "This folder does not allow lasting access. Choose another one."; }
            String answer = problem;
            new Handler(Looper.getMainLooper()).post(() -> done.accept(answer));
        }, "save-export-folder").start();
    }
    private static void use(Context context, Uri tree, boolean turnOn) throws IOException {
        ContentResolver resolver = context.getContentResolver();
        int both = Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
        resolver.takePersistableUriPermission(tree, both);
        Tree folder = new Tree(resolver, tree);
        String name = folder.name(folder.root);
        SharedPreferences prefs = prefs(context);
        String before = prefs.getString("tree", null);
        boolean on = turnOn || prefs.getBoolean("on", false);
        if (tree.toString().equals(before)) {
            SaveExport.lookAgain(context.getFilesDir(), store(prefs));
            prefs.edit().putBoolean("on", on).putString("name", name).commit();
            return;
        }
        synchronized (SaveAutoExport.class) {
            prefs.edit().clear().putBoolean("on", on).putString("tree", tree.toString()).putString("name", name).commit();
        }
        if (before != null) try { resolver.releasePersistableUriPermission(Uri.parse(before), both); } catch (RuntimeException gone) { /* already withdrawn */ }
    }

    private static SaveExport.Store store(SharedPreferences prefs) {
        String tree = prefs.getString("tree", "");
        return new SaveExport.Store() {
            public String get(String key) { return prefs.getString(key, null); }
            // another folder chosen meanwhile has nothing yet
            public void put(String key, String value) {
                synchronized (SaveAutoExport.class) {
                    if (!tree.equals(prefs.getString("tree", ""))) return;
                    SharedPreferences.Editor edit = prefs.edit().putString(key, value);
                    // on disk before the next step: a lost record would make our own ZIP look like someone else's
                    if (Looper.myLooper() == Looper.getMainLooper()) edit.apply(); else edit.commit();
                }
            }
        };
    }
    private static SaveExport.Result run(Context context, boolean checkThere) {
        SharedPreferences prefs = prefs(context);
        SaveExport.Store store = store(prefs);
        Tree folder = new Tree(context.getContentResolver(), Uri.parse(prefs.getString("tree", "")));
        SaveExport.Result result = SaveExport.run(context.getFilesDir(), new File(context.getCacheDir(), "save-export"), folder, store, checkThere);
        // no reason here: it can name the folder, and this log is part of the shareable diagnostics
        if (result.why != null) android.util.Log.w("Zakuro", "Save export: failed " + result.failed + ", folder gone " + result.gone);
        SaveExport.note(result, store);
        return result;
    }

    private static String text(String problem) { return problem.isEmpty() ? null : problem.equals(SaveExport.GONE) ? GONE : FAILED; }
    /** What is wrong now, null when the last export went well. */
    static String problem(Context context) { return text(SaveExport.problem(store(prefs(context)))); }
    /** The same, but each problem only once until an export goes well again. */
    static String untold(Context context) { return on(context) ? text(SaveExport.untold(store(prefs(context)))) : null; }

    /** Exports what changed, if the setting is on, in the background; done runs on the main thread. A save in use is tried again for a while. */
    static void start(Context caller, Runnable done) {
        Context context = caller.getApplicationContext();
        WORK.execute(() -> {
            try {
                for (int tries = 0; tries < 7 && on(context); tries++) {
                    SaveExport.Result r = run(context, false);
                    if (r.busy + r.stopped == 0) break;
                    Thread.sleep(2000);
                }
            } catch (InterruptedException | RuntimeException e) { android.util.Log.w("Zakuro", "Save export: " + e.getClass().getSimpleName()); }
            new Handler(Looper.getMainLooper()).post(done);
        });
    }
    /** How an export of all saves ended: the line to show. */
    static final class Outcome { final String text; final boolean failed; Outcome(String text, boolean failed) { this.text = text; this.failed = failed; } }
    private static boolean exportingAll; // both on the main thread only
    private static Outcome outcome;
    /** The last one not shown yet, or null. */
    static Outcome takeOutcome() { Outcome o = outcome; outcome = null; return o; }
    /**
     * Export all saves now. On a thread of its own and apart from the library's busy state: a folder that hangs must not keep
     * a game from starting. False when one is still running. done runs on the main thread, where takeOutcome has the result.
     */
    static boolean startAll(Context caller, Runnable done) {
        if (exportingAll) return false;
        exportingAll = true;
        Context context = caller.getApplicationContext();
        SaveExport.resume(); // here, so that a game started from now on is what counts
        new Thread(() -> {
            Outcome ended;
            try { ended = all(context); } catch (RuntimeException e) { ended = new Outcome(FAILED, true); }
            Outcome result = ended;
            new Handler(Looper.getMainLooper()).post(() -> { exportingAll = false; outcome = result; done.run(); });
        }, "save-export-all").start();
        return true;
    }
    private static Outcome all(Context context) {
        SaveExport.Result r = run(context, true);
        SaveExport.untold(store(prefs(context))); // what went wrong is told right here
        return r.gone ? new Outcome(GONE, true) : new Outcome(SaveExport.line(r), r.failed > 0);
    }

    /** From a game's own process, as it ends: the library may not be what comes next (another frontend). */
    static void gameEnded(Context context) {
        try { if (on(context)) context.sendBroadcast(new Intent(context, SaveAutoExport.class)); }
        catch (RuntimeException e) { android.util.Log.w("Zakuro", "Save export: " + e.getClass().getSimpleName()); } // the library's next start catches up
    }
    @Override public void onReceive(Context context, Intent intent) {
        PendingResult pending = goAsync();
        AtomicBoolean finished = new AtomicBoolean();
        Runnable finish = () -> { if (!finished.getAndSet(true)) pending.finish(); };
        new Handler(Looper.getMainLooper()).postDelayed(finish, 9000); // Android's limit for a receiver is 10 s
        start(context, finish);
    }

    /** A folder of the system picker's. Documents are named by their IDs. */
    private static final class Tree implements SaveExport.Folder {
        private final ContentResolver resolver;
        private final Uri tree;
        final String root;
        Tree(ContentResolver resolver, Uri tree) {
            this.resolver = resolver; this.tree = tree;
            root = DocumentsContract.getTreeDocumentId(tree);
        }
        private Uri uri(String document) { return DocumentsContract.buildDocumentUriUsingTree(tree, document); }

        private interface Call<T> { T run() throws IOException; }
        /** A provider's refusals arrive as any runtime exception. */
        private static <T> T safely(Call<T> call) throws IOException {
            try { return call.run(); } catch (RuntimeException e) { throw new IOException(e.getMessage() == null ? e.getClass().getSimpleName() : e.getMessage(), e); }
        }
        private Cursor row(String document, String column) throws IOException {
            Cursor cursor = resolver.query(uri(document), new String[]{column}, null, null, null);
            if (cursor != null && cursor.moveToFirst()) return cursor;
            if (cursor != null) cursor.close();
            throw new FileNotFoundException("The document is gone.");
        }
        String name(String document) throws IOException {
            return safely(() -> { try (Cursor cursor = row(document, Document.COLUMN_DISPLAY_NAME)) { return String.valueOf(cursor.getString(cursor.getColumnIndexOrThrow(Document.COLUMN_DISPLAY_NAME))); } });
        }

        @Override public String find(String name) throws IOException {
            // a missing folder lists as an empty one in some providers, so it is asked for itself first
            try (Cursor self = row(root, Document.COLUMN_DOCUMENT_ID)) { }
            catch (IOException | RuntimeException e) { throw new SaveExport.FolderGone(e); }
            return safely(() -> {
                try (Cursor cursor = resolver.query(DocumentsContract.buildChildDocumentsUriUsingTree(tree, root),
                        new String[]{Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME}, null, null, null)) {
                    if (cursor == null) throw new SaveExport.FolderGone(null);
                    if (cursor.getExtras() != null && cursor.getExtras().getBoolean(DocumentsContract.EXTRA_LOADING)) throw new IOException("The folder is still loading.");
                    int id = cursor.getColumnIndexOrThrow(Document.COLUMN_DOCUMENT_ID), title = cursor.getColumnIndexOrThrow(Document.COLUMN_DISPLAY_NAME);
                    while (cursor.moveToNext()) if (name.equals(cursor.getString(title))) return cursor.getString(id);
                    return null;
                }
            });
        }
        @Override public String create(String name) throws IOException {
            return safely(() -> {
                boolean zip = name.endsWith(".zip"); // for any other type a provider may add an ending
                Uri made = DocumentsContract.createDocument(resolver, uri(root), zip ? "application/zip" : "application/octet-stream", name);
                if (made == null) throw new IOException("The folder does not accept new files.");
                String id = DocumentsContract.getDocumentId(made);
                if (zip && !name.equals(name(id))) { delete(id); throw new IOException("The folder does not keep file names."); }
                return id;
            });
        }
        @Override public OutputStream write(String document) throws IOException {
            return safely(() -> {
                OutputStream out = resolver.openOutputStream(uri(document), "wt");
                if (out == null) throw new IOException("The folder cannot be written to.");
                return new FilterOutputStream(out) {
                    @Override public void write(byte[] bytes, int from, int count) throws IOException { out.write(bytes, from, count); }
                    @Override public void close() throws IOException {
                        try { if (out instanceof FileOutputStream) ((FileOutputStream) out).getFD().sync(); } catch (IOException pipe) { /* no file behind it */ }
                        out.close();
                    }
                };
            });
        }
        @Override public InputStream read(String document) throws IOException {
            return safely(() -> {
                InputStream in = resolver.openInputStream(uri(document));
                if (in == null) throw new IOException("The folder cannot be read.");
                return in;
            });
        }
        @Override public boolean canRename(String document) throws IOException {
            return safely(() -> { try (Cursor cursor = row(document, Document.COLUMN_FLAGS)) { return (cursor.getInt(cursor.getColumnIndexOrThrow(Document.COLUMN_FLAGS)) & Document.FLAG_SUPPORTS_RENAME) != 0; } });
        }
        @Override public String rename(String document, String name) throws IOException {
            return safely(() -> {
                Uri renamed = DocumentsContract.renameDocument(resolver, uri(document), name);
                if (renamed == null) throw new IOException("The folder could not rename a file.");
                String id = DocumentsContract.getDocumentId(renamed);
                if (!name.equals(name(id))) throw new IOException("The folder does not keep file names.");
                return id;
            });
        }
        @Override public void delete(String document) throws IOException {
            safely(() -> { if (!DocumentsContract.deleteDocument(resolver, uri(document))) throw new IOException("The folder could not remove a file."); return null; });
        }
    }
}
