package io.github.zakuro.android;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.net.Uri;
import android.provider.MediaStore;
import java.io.File;
import java.io.IOException;
import java.io.OutputStream;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Consumer;

/** Moves the finished videos in files/videos into Movies/Zakuroishi; needs no permission for the app's own entries. */
final class VideoStore {
    // ponytail: one thread is the guard against moving a file twice; only the game's process calls this
    private static final ExecutorService ONE = Executors.newSingleThreadExecutor();

    /** Every finished video that is still here; the native side's *.part files are not finished. */
    static void moveAll(ContentResolver resolver, File folder, Consumer<String> say) {
        File[] found = folder.listFiles((dir, name) -> name.endsWith(".mp4"));
        if (found != null) for (File file : found) move(resolver, file, say);
    }

    static void move(ContentResolver resolver, File file, Consumer<String> say) {
        ONE.execute(() -> {
            if (!file.isFile()) return; // already moved
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.DISPLAY_NAME, file.getName());
            values.put(MediaStore.MediaColumns.MIME_TYPE, "video/mp4");
            values.put(MediaStore.MediaColumns.RELATIVE_PATH, "Movies/Zakuroishi");
            values.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri uri = null;
            try {
                uri = resolver.insert(MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), values);
                if (uri == null) throw new IOException("no room in the video library");
                try (OutputStream out = resolver.openOutputStream(uri)) {
                    if (out == null) throw new IOException("the video could not be written");
                    java.nio.file.Files.copy(file.toPath(), out);
                }
                values.clear(); values.put(MediaStore.MediaColumns.IS_PENDING, 0);
                if (resolver.update(uri, values, null, null) != 1) throw new IOException("the video could not be published");
                file.delete();
                say.accept("Video saved to Movies/Zakuroishi");
            } catch (IOException | RuntimeException e) {
                if (uri != null) try { resolver.delete(uri, null, null); } catch (RuntimeException ignored) { }
                say.accept("Video not moved to Movies, it is kept for next time: " + e.getMessage());
            }
        });
    }
}
