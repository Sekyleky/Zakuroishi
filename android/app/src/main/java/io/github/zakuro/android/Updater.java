package io.github.zakuro.android;

import android.app.Application;
import android.app.PendingIntent;
import android.content.*;
import android.content.pm.PackageInfo;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.os.Build;
import android.widget.Toast;
import java.io.*;
import java.math.BigInteger;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.MessageDigest;
import java.util.*;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.json.JSONArray;
import org.json.JSONObject;

public final class Updater extends BroadcastReceiver {
    static final String RELEASES = "https://api.github.com/repos/Sekyleky/Zakuroishi/releases";
    static final long MAX_APK = 64L << 20, DAY = 24L * 60 * 60 * 1000;
    private static final Pattern APK = Pattern.compile("Zakuroishi-(\\d+\\.\\d+\\.\\d+)(-nightly)?\\.apk"), NIGHTLY_TAG = Pattern.compile("nightly-(\\d{8})(?:\\.(\\d+))?"),
        VERSION = Pattern.compile("(\\d+)\\.(\\d+)\\.(\\d+)(-nightly(?:\\.(\\d{8})(?:\\.(\\d+))?)?)?"), SUM = Pattern.compile("([0-9a-fA-F]{64}) [ *](.+)");

    static final class Release {
        final String tag, name, apk, apkUrl, sumsUrl;
        File file;
        Release(String tag, String name, String apk, String apkUrl, String sumsUrl) {
            this.tag = tag; this.name = name; this.apk = apk; this.apkUrl = apkUrl; this.sumsUrl = sumsUrl;
        }
        String version() {
            Matcher m = APK.matcher(apk == null ? "" : apk); if (!m.matches()) return null;
            if (m.group(2) == null) return m.group(1);
            Matcher date = NIGHTLY_TAG.matcher(tag); return m.group(1) + "-nightly" + (date.matches() ? "." + date.group(1) + (date.group(2) == null ? "" : "." + date.group(2)) : "");
        }
    }

    private static long[] parse(String name) {
        Matcher m = VERSION.matcher(name == null ? "" : name); if (!m.matches()) return null;
        return new long[]{Long.parseLong(m.group(1)), Long.parseLong(m.group(2)), Long.parseLong(m.group(3)), m.group(4) == null ? 0 : 1, m.group(5) == null ? 0 : Long.parseLong(m.group(5)), m.group(5) == null ? 0 : m.group(6) == null ? 1 : Long.parseLong(m.group(6))};
    }
    static boolean newer(String installed, String candidate) {
        long[] a = parse(installed), b = parse(candidate);
        if (a == null || b == null || (a[3] == 0 && b[3] == 1)) return false;
        for (int i = 0; i < 3; i++) if (a[i] != b[i]) return b[i] > a[i];
        return a[3] == 1 && b[3] == 1 && (b[4] > a[4] || (b[4] == a[4] && b[5] > a[5]));
    }
    static Release pick(List<Release> releases) {
        Release best = null;
        for (Release r : releases) {
            if (r.version() == null || r.apkUrl == null) continue;
            String b = best == null ? null : best.version().contains("-nightly") ? best.version() : best.version() + "-nightly";
            if (best == null || newer(b, r.version())) best = r;
        }
        return best;
    }
    static String sha256For(String sums, String file) {
        for (String line : sums.split("\n")) { Matcher m = SUM.matcher(line.trim()); if (m.matches() && m.group(2).equals(file)) return m.group(1).toLowerCase(Locale.ROOT); }
        return null;
    }
    static boolean allowed(URL url) {
        String host = url.getHost().toLowerCase(Locale.ROOT);
        return "https".equals(url.getProtocol()) && (url.getPort() == -1 || url.getPort() == 443)
            && Arrays.asList("api.github.com", "github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com").contains(host);
    }

    static SharedPreferences preferences(Context context) { return context.getSharedPreferences("updates", Context.MODE_PRIVATE); }
    static boolean due(Context context) {
        long last = preferences(context).getLong("checked", 0), now = System.currentTimeMillis();
        if (last == 0) { preferences(context).edit().putLong("checked", now).apply(); return false; }
        return GameImport.nightly(context) && preferences(context).getBoolean("auto", true) && (now - last >= DAY || now < last);
    }
    static String installed(Context context) {
        try { return context.getPackageManager().getPackageInfo(context.getPackageName(), 0).versionName; } catch (PackageManager.NameNotFoundException e) { return "?"; }
    }

    static Release find(Context context) throws Exception {
        ByteArrayOutputStream json = new ByteArrayOutputStream();
        fetch(RELEASES + "?per_page=10", 1 << 20, json);
        Release r = pick(releases(new String(json.toByteArray(), StandardCharsets.UTF_8)));
        return r == null || !newer(installed(context), r.version()) ? null : r;
    }
    static Release check(Context context) throws Exception {
        Release r = find(context);
        if (r != null) r.file = download(context, r);
        return r;
    }
    static File download(Context context, Release r) throws Exception {
        if (r.sumsUrl == null) throw new IOException("Release " + r.tag + " has no SHA256SUMS file, so it cannot be checked.");
        ByteArrayOutputStream sums = new ByteArrayOutputStream(); fetch(r.sumsUrl, 64 << 10, sums);
        String want = sha256For(new String(sums.toByteArray(), StandardCharsets.UTF_8), r.apk);
        if (want == null) throw new IOException("The release's SHA256SUMS does not list " + r.apk + ".");
        File file = new File(context.getCacheDir(), "update.apk");
        try {
            String got; try (OutputStream out = new FileOutputStream(file)) { got = fetch(r.apkUrl, MAX_APK, out); }
            if (!got.equals(want)) throw new IOException("The download does not match its SHA-256 checksum. Nothing was installed.");
            verify(context, file, r.version());
            return file;
        } catch (Exception e) { file.delete(); throw e; }
    }
    private static List<Release> releases(String json) throws Exception {
        JSONArray list = new JSONArray(json);
        List<Release> out = new ArrayList<>();
        for (int i = 0; i < list.length(); i++) {
            JSONObject release = list.getJSONObject(i); JSONArray assets = release.optJSONArray("assets");
            String apk = null, apkUrl = null, sumsUrl = null;
            for (int j = 0; assets != null && j < assets.length(); j++) {
                JSONObject asset = assets.getJSONObject(j); String name = asset.optString("name");
                if (apk == null && APK.matcher(name).matches()) { apk = name; apkUrl = asset.optString("browser_download_url", null); }
                else if (name.startsWith("SHA256SUMS") && name.endsWith(".txt")) sumsUrl = asset.optString("browser_download_url", null);
            }
            out.add(new Release(release.optString("tag_name"), release.optString("name"), apk, apkUrl, sumsUrl));
        }
        return out;
    }
    private static String fetch(String address, long max, OutputStream out) throws Exception {
        URL url = new URL(address);
        for (int hop = 0; hop < 5; hop++) {
            if (!allowed(url)) throw new IOException("Refusing to download from " + url.getHost() + ".");
            HttpURLConnection c = (HttpURLConnection) url.openConnection();
            try {
                c.setInstanceFollowRedirects(false); c.setConnectTimeout(15000); c.setReadTimeout(30000);
                c.setRequestProperty("User-Agent", "Zakuroishi-Updater");
                int code = c.getResponseCode(); String next = c.getHeaderField("Location");
                if (code / 100 == 3 && next != null) { url = new URL(url, next); continue; }
                if (code != 200) throw new IOException("GitHub answered HTTP " + code + ".");
                if (c.getContentLengthLong() > max) throw new IOException("The download is larger than expected.");
                MessageDigest sha = MessageDigest.getInstance("SHA-256"); byte[] buffer = new byte[65536]; long total = 0;
                try (InputStream in = c.getInputStream()) {
                    for (int n; (n = in.read(buffer)) > 0; ) {
                        if ((total += n) > max) throw new IOException("The download is larger than expected.");
                        sha.update(buffer, 0, n); out.write(buffer, 0, n);
                    }
                }
                return String.format("%064x", new BigInteger(1, sha.digest()));
            } finally { c.disconnect(); }
        }
        throw new IOException("Too many redirects.");
    }
    private static void verify(Context context, File apk, String version) throws IOException {
        PackageManager pm = context.getPackageManager(); PackageInfo got = pm.getPackageArchiveInfo(apk.getPath(), PackageManager.GET_SIGNING_CERTIFICATES), mine;
        try { mine = pm.getPackageInfo(context.getPackageName(), PackageManager.GET_SIGNING_CERTIFICATES); } catch (PackageManager.NameNotFoundException e) { throw new IOException(e); }
        if (got == null || !context.getPackageName().equals(got.packageName)) throw new IOException("The download is not a Zakuroishi APK.");
        // Releases rotate keys: the installed signer must be the download's signer or in its signing history.
        if (got.signingInfo == null || mine.signingInfo == null || !Arrays.asList(got.signingInfo.hasMultipleSigners() ? got.signingInfo.getApkContentsSigners()
                : got.signingInfo.getSigningCertificateHistory()).containsAll(Arrays.asList(mine.signingInfo.getApkContentsSigners())))
            throw new IOException("The download is not signed with this app's key. Nothing was installed.");
        if (!version.equals(got.versionName)) throw new IOException("The download is version " + got.versionName + ", not " + version + " as its release says. Nothing was installed.");
        if (got.getLongVersionCode() < mine.getLongVersionCode()) throw new IOException("The download is older than the installed app.");
    }
    static void install(Context context, File apk) throws IOException {
        try {
            if (Application.getProcessName().endsWith(":game")) throw new IOException("Updates install from the library only.");
            if (BuildService.running()) throw new IOException("Wait for the native code build to finish, then install the update.");
            File[] saves = new File(context.getFilesDir(), "savedata").listFiles();
            if (saves != null) for (File dir : saves) if (dir.getName().matches("[0-9A-F]{16}"))
                if (!SaveExport.giveWay(dir.getName())) try (SaveArchive.Guard free = SaveArchive.lock(context.getFilesDir(), dir.getName())) { }
            PackageInstaller installer = context.getPackageManager().getPackageInstaller();
            PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            params.setAppPackageName(context.getPackageName());
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
            int id = installer.createSession(params);
            try (PackageInstaller.Session session = installer.openSession(id)) {
                try (OutputStream out = session.openWrite("base.apk", 0, apk.length())) { Files.copy(apk.toPath(), out); session.fsync(out); }
                catch (IOException | RuntimeException e) { session.abandon(); throw e; }
                int mutable = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ? PendingIntent.FLAG_MUTABLE : 0;
                session.commit(PendingIntent.getBroadcast(context, id, new Intent(context, Updater.class), PendingIntent.FLAG_UPDATE_CURRENT | mutable).getIntentSender());
            }
        } finally { apk.delete(); }
    }
    private static Intent confirm;
    private static int session;
    static void confirmPending(Context context) {
        if (confirm == null) return;
        if (context.getPackageManager().getPackageInstaller().getSessionInfo(session) == null) { confirm = null; return; }
        android.app.ActivityManager.RunningAppProcessInfo me = new android.app.ActivityManager.RunningAppProcessInfo();
        android.app.ActivityManager.getMyMemoryState(me);
        if (me.importance != android.app.ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND || BuildService.running()) return;
        context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        confirm = null;
    }
    @Override public void onReceive(Context context, Intent intent) {
        int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
        if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
            confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT);
            session = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1);
            confirmPending(context);
        } else if (status != PackageInstaller.STATUS_SUCCESS)
            Toast.makeText(context, status == PackageInstaller.STATUS_FAILURE_ABORTED ? "Update cancelled." : "Update failed: " + intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE), Toast.LENGTH_LONG).show();
    }
}
