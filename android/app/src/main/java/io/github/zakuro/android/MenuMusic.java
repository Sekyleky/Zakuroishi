package io.github.zakuro.android;

import android.app.ActivityManager;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.res.AssetFileDescriptor;
import android.media.*;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import java.io.*;
import java.util.*;
import java.util.function.Consumer;

/**
 * Background music of the library, and only of the library. The four built-in loops play from a static
 * AudioTrack with a loop point, so the wrap is sample-exact and nothing of ours runs while it plays. Decoding one takes
 * seconds, so the first time MediaPlayer plays the file meanwhile, and the decoded loop takes over at the next start; the
 * cache folder keeps it for the next process. The user's own song always goes through MediaPlayer. Only the track in use
 * is kept: over a pause, a look elsewhere and Off, until a game shows or KEEP has passed. With the music off nothing gets loaded or written. Main thread only, apart from the two workers.
 * Credits: the four tracks are original music made for this app. A soundfont credit, if one is needed, goes here.
 */
public final class MenuMusic {
    static final String K_TRACK = "menu_music", K_VOLUME = "menu_music_volume";
    static final String[] NAMES = {"Off", "Lofi", "Spring", "Gadget", "Galaxy", "Custom"};
    static final int OFF = 0, LOFI = 1, CUSTOM = 5, DEFAULT_VOLUME = 40;
    static final int QUIET = 0, PAUSE = -1;
    static final long MAX_SONG = 50L << 20;
    /** Frames the encode script puts before the loop (and behind it), so the encoder never sees an edge. */
    private static final int PAD = 4096;
    private static final String SONG = "menu_music_custom";
    /** How long a silent track stays decoded (about 14 MB), and when to look whether a game took over, in ms. */
    private static final long KEEP = 60_000, LOOK = 3000;
    /** A decoder that gives nothing for this long is stuck; a slow one that keeps going gets all the time it needs. */
    private static final long STUCK = 10_000;
    /** Game usage: the media stream, and not counted as "another app is playing media" below. */
    static AudioAttributes attributes() { // not a constant: the host check loads this class without Android
        return new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_GAME).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build();
    }

    private MenuMusic() {}

    /** What should sound: a track (1..5), PAUSE (keep the place) or QUIET. */
    static int want(int track, int volume, boolean visible, boolean gameShown, boolean focusLost, boolean focusPaused, boolean hasSong) {
        if (track <= OFF || track > CUSTOM || volume <= 0 || !visible || gameShown || focusLost) return QUIET;
        if (focusPaused) return PAUSE;
        return track == CUSTOM && !hasSong ? LOFI : track;
    }

    static final int MEMORY = 0, CACHE = 1, PLAYER = 2, PLAYER_AND_DECODE = 3;
    /** Where a start gets a built-in track from. */
    static int source(boolean inMemory, boolean cached, boolean decoding) {
        return inMemory ? MEMORY : cached ? CACHE : decoding ? PLAYER : PLAYER_AND_DECODE;
    }

    // ---- the decoded loop on disk: key, sample rate, samples; one file, so the next track replaces it ----

    /** Fills pcm and returns the sample rate; 0 if the file is missing, cut short or of another track or app version. */
    static int readCache(File file, String key, byte[] pcm) {
        try (DataInputStream in = new DataInputStream(new FileInputStream(file))) { // no buffer: the samples go straight in
            if (!in.readUTF().equals(key)) return 0;
            int rate = in.readInt();
            in.readFully(pcm);
            return rate > 0 && in.read() < 0 ? rate : 0;
        } catch (IOException e) { return 0; }
    }
    /** False, with no file left behind, when there is no room for it or it is no longer wanted. */
    static boolean writeCache(File file, String key, int rate, byte[] pcm, java.util.function.BooleanSupplier wanted) {
        File part = new File(file.getPath() + ".part");
        boolean whole = false;
        try (FileOutputStream raw = new FileOutputStream(part)) {
            DataOutputStream out = new DataOutputStream(raw);
            out.writeUTF(key); out.writeInt(rate);
            int at = 0;
            for (int n; at < pcm.length && wanted.getAsBoolean(); at += n) out.write(pcm, at, n = Math.min(1 << 20, pcm.length - at));
            raw.getFD().sync(); // the name must not outlive the samples
            whole = at == pcm.length;
        } catch (IOException e) { whole = false; }
        boolean kept = whole && part.renameTo(file);
        if (!kept) part.delete();
        return kept;
    }

    // ---- stored values ----

    private static SharedPreferences prefs(Context c) { return c.getSharedPreferences("launcher", Context.MODE_MULTI_PROCESS); } // the interface's own file
    static int track(Context c) { return Math.max(OFF, Math.min(CUSTOM, prefs(c).getInt(K_TRACK, LOFI))); }
    static int volume(Context c) { return Math.max(0, Math.min(100, prefs(c).getInt(K_VOLUME, DEFAULT_VOLUME))); }
    static boolean hasSong(Context c) { return song(c).isFile(); }
    private static File song(Context c) { return new File(c.getFilesDir(), SONG); }
    private static void setTrack(Context c, int track) { prefs(c).edit().putInt(K_TRACK, track).apply(); }

    /** For the settings file; the song itself is never part of it. */
    static Map<String, Object> exported(Context c) {
        Map<String, Object> out = new LinkedHashMap<>();
        out.put("track", NAMES[track(c)].toLowerCase(Locale.ROOT)); out.put("volume", volume(c));
        return out;
    }
    /** Throws IllegalArgumentException; returns {track, volume}. */
    static int[] parse(Object value) {
        if (value instanceof Map<?, ?>) {
            Map<?, ?> map = (Map<?, ?>) value;
            Object name = map.get("track"), volume = map.get("volume");
            if (map.size() == 2 && volume instanceof Number) {
                double v = ((Number) volume).doubleValue();
                for (int i = 0; i < NAMES.length; i++)
                    if (NAMES[i].toLowerCase(Locale.ROOT).equals(name) && v >= 0 && v <= 100) return new int[]{i, (int) Math.round(v)};
            }
        }
        throw new IllegalArgumentException("Invalid menu music settings");
    }
    static void restore(Context c, Object value) {
        int[] v = parse(value);
        prefs(c).edit().putInt(K_TRACK, v[0]).putInt(K_VOLUME, v[1]).apply();
        if (main != null) main.post(MenuMusic::apply); // the import runs off the main thread
    }

    // ---- the player ----

    private static Context app;
    private static Handler main;
    private static boolean visible, focusHeld, focusLost, focusPaused, retried;
    private static int loaded;              // the track in the player or on its way there; 0 = nothing
    private static volatile int generation; // a release makes every load under way stale
    private static AudioTrack track;        // the decoded loop; may wait here while player still sounds
    private static MediaPlayer player;      // prepared; it is the one that sounds, until play() drops it for track
    private static boolean fromCache;       // track has just been read from the cache folder: for the log
    private static VolumeShaper fade;
    private static boolean playing;
    private static AudioFocusRequest request;
    private static MediaPlayer pending; // player from the start of its preparing, so dropPlayer() can release it

    private static final Runnable APPLY = MenuMusic::apply, RELEASE = MenuMusic::release,
            GAME = () -> { if (gameShown()) release(); }; // the game gets the memory

    /** The library's onResume (true) and onPause (false): a game, another app or the screen going off all pause it. */
    static void shown(Context c, boolean shown) {
        app = c.getApplicationContext();
        if (main == null) main = new Handler(Looper.getMainLooper());
        visible = shown; focusLost = false; focusPaused = false; retried = false;
        main.removeCallbacks(APPLY);
        apply();
    }

    /** Makes the player match the settings and the moment. */
    static void apply() {
        if (app == null) return;
        int choice = track(app), volume = volume(app);
        int now = want(choice, volume, visible, false, focusLost, focusPaused, hasSong(app));
        if (now != QUIET && !focusHeld && !focusPaused) {
            // a game still on a screen (second display, or just closing) or another app's music: stay silent, look once more
            if (gameShown() || otherMedia() || !takeFocus()) {
                now = QUIET;
                if (!retried) { retried = true; main.postDelayed(APPLY, 1500); }
            }
        }
        main.removeCallbacks(RELEASE); main.removeCallbacks(GAME);
        if (now == QUIET) {
            pause(); dropFocus();
            if ((choice == OFF || volume == 0) && track == null) release(); // stops a decode under way
            if (loaded != 0) { main.postDelayed(GAME, LOOK); main.postDelayed(RELEASE, KEEP); }
        } else if (now == PAUSE) pause();
        else if (now != loaded) { release(); load(now); }
        else { setVolume(volume); play(); }
    }

    private static boolean gameShown() {
        List<ActivityManager.RunningAppProcessInfo> all = app.getSystemService(ActivityManager.class).getRunningAppProcesses();
        if (all != null) for (ActivityManager.RunningAppProcessInfo p : all)
            if ((p.processName.endsWith(":game") || p.processName.endsWith(":lowpower"))
                    && p.importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_VISIBLE) return true;
        return false;
    }
    private static boolean otherMedia() {
        for (AudioPlaybackConfiguration c : app.getSystemService(AudioManager.class).getActivePlaybackConfigurations())
            if (c.getAudioAttributes().getUsage() == AudioAttributes.USAGE_MEDIA) return true;
        return false;
    }
    private static boolean takeFocus() {
        if (request == null) request = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN).setAudioAttributes(attributes())
                .setWillPauseWhenDucked(true).setOnAudioFocusChangeListener(change -> {
                    if (change == AudioManager.AUDIOFOCUS_LOSS) { focusLost = true; focusHeld = false; } // until the library is shown again
                    else focusPaused = change != AudioManager.AUDIOFOCUS_GAIN;
                    apply();
                }, main).build();
        return focusHeld = app.getSystemService(AudioManager.class).requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
    }
    private static void dropFocus() {
        if (focusHeld) app.getSystemService(AudioManager.class).abandonAudioFocusRequest(request);
        focusHeld = false; focusPaused = false;
    }

    private static void load(int which) {
        loaded = which;
        int mine = generation;
        if (which == CUSTOM) { loadSong(mine); return; }
        Context c = app;
        String name = "music_" + NAMES[which].toLowerCase(Locale.ROOT);
        // by name: the build makes no R class
        int raw = c.getResources().getIdentifier(name, "raw", c.getPackageName());
        int size = c.getResources().getIdentifier(name + "_frames", "integer", c.getPackageName());
        if (raw == 0 || size == 0) return;
        int frames = c.getResources().getInteger(size);
        new Thread(() -> {
            AudioTrack made = null;
            boolean cached = false;
            try {
                byte[] pcm = new byte[frames * 4]; // 16-bit stereo
                File file = cache(c);
                String key;
                try (AssetFileDescriptor source = c.getResources().openRawResourceFd(raw)) { // the installed app's date: an update decodes again
                    key = "1 " + name + ' ' + frames + ' ' + source.getLength() + ' ' + new File(c.getPackageCodePath()).lastModified();
                }
                long start = android.os.SystemClock.elapsedRealtime();
                int rate = readCache(file, key, pcm);
                cached = source(false, rate > 0, false) == CACHE;
                if (cached) android.util.Log.i("MenuMusic", name + " read from the cache in " + (android.os.SystemClock.elapsedRealtime() - start) + " ms");
                else {
                    main.post(() -> { if (mine == generation) loadFile(c, raw, mine); });
                    if (mine == generation) file.delete(); // another track's, or stale
                    rate = decode(c, raw, pcm, mine);
                    if (rate > 0 && !writeCache(file, key, rate, pcm, () -> mine == generation) && mine == generation)
                        android.util.Log.w("MenuMusic", "Cannot keep " + name + " in the cache");
                }
                if (rate > 0 && mine == generation) made = loop(pcm, rate, frames);
            } catch (IOException | RuntimeException | OutOfMemoryError e) {
                android.util.Log.w("MenuMusic", "Cannot decode " + name, e);
            }
            AudioTrack result = made; boolean read = cached;
            main.post(() -> {
                if (mine != generation) { if (result != null) result.release(); return; }
                if (result == null) { if (read || pending == null) loadFile(c, raw, mine); return; } // not sample-exact, but not silent
                track = result; fromCache = read;
                apply(); // leaves a player that sounds alone
            });
        }, "MenuMusic").start();
    }
    private static File cache(Context c) { return new File(c.getCacheDir(), "menu_music.pcm"); }

    /** The samples in a static track that repeats them. */
    private static AudioTrack loop(byte[] pcm, int rate, int frames) throws IOException {
        AudioTrack result = new AudioTrack.Builder().setAudioAttributes(attributes())
                .setAudioFormat(new AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT).setSampleRate(rate)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build())
                .setTransferMode(AudioTrack.MODE_STATIC).setBufferSizeInBytes(pcm.length).build();
        if (result.write(pcm, 0, pcm.length) != pcm.length || result.setLoopPoints(0, frames, -1) != AudioTrack.SUCCESS) {
            result.release();
            throw new IOException("AudioTrack refused the loop");
        }
        return result;
    }

    /** Fills pcm with the loop, which starts at frame PAD of the file, and returns its sample rate; 0 if it is no longer wanted. */
    private static int decode(Context c, int raw, byte[] pcm, int mine) throws IOException {
        MediaExtractor extractor = new MediaExtractor();
        MediaCodec codec = null;
        try (AssetFileDescriptor file = c.getResources().openRawResourceFd(raw)) {
            extractor.setDataSource(file.getFileDescriptor(), file.getStartOffset(), file.getLength());
            MediaFormat format = extractor.getTrackFormat(0);
            extractor.selectTrack(0);
            int rate = format.getInteger(MediaFormat.KEY_SAMPLE_RATE);
            int skip = PAD * 4, at = 0;
            codec = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
            codec.configure(format, null, null, 0);
            codec.start();
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            boolean fed = false, ended = false;
            long start = android.os.SystemClock.elapsedRealtime(), moved = start;
            while (at < pcm.length && !ended) {
                if (mine != generation) return 0;
                boolean busy = false;
                for (int in; !fed && (in = codec.dequeueInputBuffer(0)) >= 0; busy = true) {
                    int n = extractor.readSampleData(codec.getInputBuffer(in), 0);
                    fed = n < 0;
                    codec.queueInputBuffer(in, 0, Math.max(0, n), Math.max(0, extractor.getSampleTime()), fed ? MediaCodec.BUFFER_FLAG_END_OF_STREAM : 0);
                    extractor.advance();
                }
                for (int out; !ended && (out = codec.dequeueOutputBuffer(info, busy ? 0 : 2000)) >= 0; busy = true) {
                    java.nio.ByteBuffer data = codec.getOutputBuffer(out);
                    data.limit(info.offset + info.size).position(info.offset);
                    int drop = Math.min(skip, data.remaining());
                    data.position(data.position() + drop); skip -= drop;
                    int take = Math.min(data.remaining(), pcm.length - at);
                    data.get(pcm, at, take); at += take;
                    codec.releaseOutputBuffer(out, false);
                    ended = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                }
                long now = android.os.SystemClock.elapsedRealtime();
                if (busy) moved = now; else if (now - moved > STUCK) throw new IOException("The decoder stopped");
            }
            android.util.Log.i("MenuMusic", c.getResources().getResourceEntryName(raw) + " decoded in " + (android.os.SystemClock.elapsedRealtime() - start) + " ms");
            if (at < pcm.length) throw new IOException("Short decode: " + at + " of " + pcm.length + " bytes");
            return rate;
        } finally {
            if (codec != null) codec.release();
            extractor.release();
        }
    }

    private static void loadSong(int mine) { cache(app).delete(); loadPlayer(mine, made -> made.setDataSource(song(app).getPath()), MenuMusic::songFailed); }
    /**
     * A built-in track that is not decoded yet, or cannot be: Android's own player repeats the whole file. PAD frames on both
     * sides of the loop repeat its other end, so the wrap stumbles by about 0.2 s; at the start the fade-in covers them.
     */
    private static void loadFile(Context c, int raw, int mine) {
        loadPlayer(mine, made -> {
            try (AssetFileDescriptor file = c.getResources().openRawResourceFd(raw)) { made.setDataSource(file); }
        }, () -> {
            android.util.Log.w("MenuMusic", "Android's player cannot play the track");
            dropPlayer(); playing = false; apply(); // on to the decoded loop, now or when it is ready
        });
    }
    private interface Source { void set(MediaPlayer made) throws IOException; }
    private static void loadPlayer(int mine, Source source, Runnable failed) {
        MediaPlayer made = new MediaPlayer();
        try {
            made.setAudioAttributes(attributes());
            source.set(made);
            made.setLooping(true);
            made.setOnPreparedListener(m -> { if (pending == m) { player = m; apply(); } });
            made.setOnErrorListener((m, what, extra) -> { if (pending == m) failed.run(); return true; });
            made.prepareAsync();
            pending = made;
        } catch (IOException | RuntimeException e) {
            made.release();
            failed.run();
        }
    }
    private static void songFailed() {
        release();
        if (track(app) != CUSTOM) return; // switched away or off meanwhile
        setTrack(app, LOFI);
        android.widget.Toast.makeText(app, "Android can't play that song. Playing Lofi.", android.widget.Toast.LENGTH_SHORT).show();
        apply();
    }

    private static void setVolume(int percent) {
        float v = percent / 100f;
        if (track != null) track.setVolume(v);
        if (player != null) player.setVolume(v, v);
    }
    private static void play() {
        if (playing || track == null && player == null) return;
        if (fade != null) fade.close();
        if (track != null) dropPlayer(); // the decoded loop takes over from here
        android.util.Log.i("MenuMusic", NAMES[loaded] + " starts from "
                + new String[]{"memory", "cache", "player"}[source(track != null && !fromCache, track != null, true)]);
        fromCache = false;
        VolumeShaper.Configuration in = new VolumeShaper.Configuration.Builder().setDuration(1000)
                .setCurve(new float[]{0, 1}, new float[]{0, 1}).build();
        fade = track != null ? track.createVolumeShaper(in) : player.createVolumeShaper(in);
        fade.apply(VolumeShaper.Operation.PLAY);
        if (track != null) track.play(); else player.start();
        playing = true;
    }
    private static void pause() {
        if (!playing) return;
        if (player != null) player.pause(); else if (track != null) track.pause();
        playing = false;
    }
    private static void dropPlayer() {
        if (pending != null) pending.release(); // the prepared player is this same object
        player = null; pending = null;
    }
    private static void release() {
        generation++;
        playing = false; loaded = 0;
        if (fade != null) fade.close();
        if (track != null) track.release();
        dropPlayer();
        fade = null; track = null; fromCache = false;
    }

    // ---- the custom song ----

    static Intent picker() { return new Intent(Intent.ACTION_OPEN_DOCUMENT).setType("audio/*").addCategory(Intent.CATEGORY_OPENABLE); }

    /** Copies the picked file into the app's storage and selects it; done gets one short message, on the main thread. */
    static void choose(Context c, Uri uri, Consumer<String> done) {
        Context context = c.getApplicationContext();
        Handler ui = new Handler(Looper.getMainLooper());
        new Thread(() -> {
            File part = new File(context.getFilesDir(), SONG + ".part");
            String error = null;
            try {
                try (InputStream in = context.getContentResolver().openInputStream(uri); OutputStream out = new FileOutputStream(part)) {
                    if (in == null) throw new IOException("No data");
                    if (!copy(in, out, MAX_SONG)) error = "That file is too large. The limit is 50 MB.";
                }
                if (error == null && !playable(part)) error = "Android can't play that file.";
                if (error == null && !part.renameTo(song(context))) error = "The song could not be saved.";
            } catch (IOException | RuntimeException e) {
                error = "The song could not be copied.";
            }
            part.delete();
            String said = error;
            ui.post(() -> {
                if (said == null) { // a file that was refused changes nothing: not the choice, not the old song
                    release(); // the old song may be in the player
                    setTrack(context, CUSTOM);
                    apply();
                }
                done.accept(said == null ? "Custom song added." : said);
            });
        }, "MenuMusicCopy").start();
    }
    /** False, with the copy stopped, when in holds more than max bytes. */
    static boolean copy(InputStream in, OutputStream out, long max) throws IOException {
        byte[] buffer = new byte[1 << 16];
        long total = 0;
        for (int n; (n = in.read(buffer)) >= 0;) {
            if ((total += n) > max) return false;
            out.write(buffer, 0, n);
        }
        return true;
    }
    private static boolean playable(File file) {
        MediaPlayer probe = new MediaPlayer();
        try {
            probe.setDataSource(file.getPath());
            probe.prepare();
            for (MediaPlayer.TrackInfo t : probe.getTrackInfo()) if (t.getTrackType() == MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_AUDIO) return true;
            return false;
        } catch (IOException | RuntimeException e) {
            return false;
        } finally {
            probe.release();
        }
    }
    static void removeSong(Context c) {
        release();
        song(c).delete();
        if (track(c) == CUSTOM) setTrack(c, LOFI);
        apply();
    }
}
