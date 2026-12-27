package io.github.zakuro.android;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import java.io.FileInputStream;
import java.io.IOException;

/** Public launch boundary. The NativeActivity itself remains private. */
public final class FrontendLaunch extends Activity {
    /** Low-performance mode's Reset: starts the game once its process has ended, which is when its save lock is free. */
    private void again(String id, int tries) {
        if(isFinishing()) return;
        try(SaveArchive.Guard free=SaveArchive.lock(getFilesDir(),id)) { tries=0; } catch(IOException busy) { }
        if(tries>0) { getWindow().getDecorView().postDelayed(retry(id,tries-1),100); return; }
        try { start(id); } catch(Exception e) { fail(e); }
    }
    /** GameLaunch answers with this activity when low-performance mode must ask first. */
    private void start(String id) throws Exception {
        Intent game=GameLaunch.intent(this,id);
        if(game.getBooleanExtra("stale",false)) { stale(id); return; }
        if(game.getComponent()!=null && FrontendLaunch.class.getName().equals(game.getComponent().getClassName())) ask(id);
        else {
            GameLaunch.askResume(this,id,resume -> { startActivity(GameLaunch.resume(game,resume)); finish(); },this::finish);
            android.content.Context app=getApplicationContext();
            new Thread(()->GameLaunch.tidySpots(app),"quick-resume").start(); // the library may never open; this game's spot is safe from it by now
        }
    }
    /** The copy and the save's digest take a while for a large save, so they run here, one at a time, and finish even if left. */
    private static final java.util.concurrent.ExecutorService COPIES = java.util.concurrent.Executors.newSingleThreadExecutor();
    private static final java.util.Set<String> COPYING = java.util.concurrent.ConcurrentHashMap.newKeySet();
    private AlertDialog busy;
    private interface Work<T> { T run() throws Exception; }
    private interface Then<T> { void accept(T result) throws Exception; }
    private <T> void backingUp(String id, Work<T> work, Then<T> then) {
        if(!COPYING.add(id)) {
            android.widget.Toast.makeText(this,"Still backing up this game's save. Try again in a moment.",android.widget.Toast.LENGTH_LONG).show();
            finish(); return;
        }
        busy=new AlertDialog.Builder(this).setMessage("Backing up save\u2026").setNegativeButton("Cancel",(d,w)->finish()).setOnCancelListener(d->finish()).create();
        busy.setCanceledOnTouchOutside(false); busy.show();
        COPIES.execute(()->{
            T result=null; Exception failed=null;
            try { result=work.run(); } catch(Exception e) { failed=e; } finally { COPYING.remove(id); }
            T done=result; Exception error=failed;
            runOnUiThread(()->{
                if(isFinishing() || isDestroyed()) return; // left: nothing starts
                busy.dismiss();
                try { if(error!=null) fail(new IOException("Not started, because the save could not be backed up first. "+error.getMessage(),error)); else then.accept(done); }
                catch(Exception e) { fail(e); }
            });
        });
    }
    @Override protected void onDestroy() {
        if(busy!=null) busy.dismiss();
        super.onDestroy();
    }
    private void ask(String id) {
        boolean[] handPlaced=new boolean[1];
        java.io.File files=getFilesDir(), addons=GameImport.addonsDir(this,id);
        backingUp(id,()->{
            SaveExport.waitAside(id);
            try(SaveArchive.Guard guard=SaveArchive.lock(files,id)) {
                handPlaced[0]=!SaveArchive.userDir(files,id).equals(files.toPath().toRealPath().resolve("savedata/"+id+"/user"));
                return SaveArchive.lowModeCheck(files,id,SaveArchive.addonsUsed(addons));
            }
        },save->{
            if(save==null) start(id); else question(id,save,handPlaced[0]);
        });
    }
    private void question(String id, String save, boolean handPlaced) {
        java.io.File files=getFilesDir();
        AlertDialog question=new AlertDialog.Builder(this)
            .setMessage("This game has an update or DLC that low-performance mode doesn't use. Playing may damage or reset your save. A backup was made."
                + " Find it in the Files app: Zakuroishi saves > this game > Copies made before low-performance mode."
                + (handPlaced ? "\n\nThis game keeps its saves inside its imported files: to restore the backup, add the game again first." : ""))
            .setNegativeButton("Cancel",(d,w)->finish()).setOnCancelListener(d->finish())
            .setPositiveButton("Play anyway",(d,w)->backingUp(id,()->{
                SaveExport.waitAside(id);
                try(SaveArchive.Guard guard=SaveArchive.lock(files,id)) { return SaveArchive.confirmLowMode(files,id,save); }
            },confirmed->start(id))).create(); // start asks again if the save changed meanwhile
        question.show();
        question.getButton(AlertDialog.BUTTON_NEGATIVE).setFocusableInTouchMode(true);
        question.getButton(AlertDialog.BUTTON_NEGATIVE).requestFocus();
    }
    private void stale(String id) {
        new AlertDialog.Builder(this).setMessage("This code is for another version of the game. In the library, open the game's Settings and choose Replace native game code.")
            .setPositiveButton("OK",(d,w)->{ startActivity(new Intent(this,Launcher.class)); finish(); })
            .setOnCancelListener(d->finish()).show();
    }
    private void fail(Exception e) {
        new AlertDialog.Builder(this).setTitle("Couldn't launch this game")
            .setMessage("Import this game into Zakuroishi first. Frontend references use the installed game's settings and saves.\n\n"+e.getMessage())
            .setPositiveButton("Open library",(d,w)->{ startActivity(new Intent(this,Launcher.class)); finish(); })
            .setNegativeButton("Close",(d,w)->finish()).setOnCancelListener(d->finish()).show();
    }
    private Runnable retry(String id, int tries) { return ()->again(id,tries); }
    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        try {
            Intent request=getIntent();
            if (!Intent.ACTION_VIEW.equals(request.getAction())) throw new IOException("Expected a game launch request");
            Uri uri=request.getData();
            if(uri==null) throw new IOException("No game reference supplied");
            String id;
            if("zakuro".equals(uri.getScheme())) {
                if(!"game".equals(uri.getHost()) || uri.getPathSegments().size()!=1 || uri.getQuery()!=null || uri.getFragment()!=null)
                    throw new IOException("Expected zakuro://game/TITLE_ID");
                id=FrontendReference.validId(uri.getLastPathSegment());
            } else if("content".equals(uri.getScheme())) {
                try(ParcelFileDescriptor descriptor=getContentResolver().openFileDescriptor(uri,"r")) {
                    if(descriptor==null) throw new IOException("Cannot open frontend reference");
                    try(FileInputStream in=new ParcelFileDescriptor.AutoCloseInputStream(descriptor)) { id=FrontendReference.read(in.getChannel()); }
                }
            } else throw new IOException("Use a content URI or Zakuroishi game link");
            if(request.getBooleanExtra("stale",false)) stale(id);
            else if(request.getBooleanExtra("again",false)) again(id,30);
            // as the library: a build's compile threads would contend with the game
            else if(BuildService.running()) { android.widget.Toast.makeText(this,"A game build is running. Wait for it to finish.",android.widget.Toast.LENGTH_LONG).show(); finish(); }
            else start(id);
        } catch(Exception e) { fail(e); }
    }
}
