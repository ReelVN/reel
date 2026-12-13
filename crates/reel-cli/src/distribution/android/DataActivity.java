package org.reelvn;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.NativeActivity;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.UriPermission;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.util.Log;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;

/** Included only in games with a separate data folder. */
public final class DataActivity extends Activity {
    private static final int PICK_FOLDER = 1;
    private static final int READ = Intent.FLAG_GRANT_READ_URI_PERMISSION;
    private boolean picking;

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        picking = state != null && state.getBoolean("picking");
        if (!picking) load(null);
    }

    @Override protected void onSaveInstanceState(Bundle state) {
        state.putBoolean("picking", picking);
        super.onSaveInstanceState(state);
    }

    private void prompt(boolean retry) {
        if (isFinishing() || isDestroyed()) return;
        boolean zh = "zh".equals(Locale.getDefault().getLanguage());
        String message = zh
                ? "请选择随游戏提供的 data 文件夹。游戏会直接读取其中的资源，请保留此文件夹。"
                : "Choose the data folder supplied with this game. Keep it on this device so the game can read it directly.";
        if (retry) {
            message = (zh ? "找不到匹配的资源文件。\n\n" : "Matching game files could not be opened.\n\n") + message;
        }
        new AlertDialog.Builder(this)
                .setTitle(getTitle())
                .setMessage(message)
                .setPositiveButton(zh ? "选择文件夹" : "Choose folder", (dialog, button) -> {
                    picking = true;
                    Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                    intent.putExtra(Intent.EXTRA_LOCAL_ONLY, true);
                    intent.addFlags(READ | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
                    startActivityForResult(intent, PICK_FOLDER);
                })
                .setNegativeButton(android.R.string.cancel, (dialog, button) -> finish())
                .setOnCancelListener(dialog -> finish())
                .show();
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        picking = false;
        if (request == PICK_FOLDER && result == RESULT_OK && data != null && data.getData() != null) {
            load(data.getData());
        } else {
            finish();
        }
    }

    private void load(Uri selected) {
        // The documents provider can live in another process. Keep its calls off the UI thread.
        new Thread(() -> {
            try {
                ContentResolver resolver = getContentResolver();
                List<UriPermission> folders = resolver.getPersistedUriPermissions();
                if (selected == null && folders.isEmpty()) {
                    runOnUiThread(() -> prompt(false));
                    return;
                }
                Uri tree = selected != null ? selected : folders.get(0).getUri();
                Intent game = prepareGame(tree);
                if (selected != null) {
                    resolver.takePersistableUriPermission(tree, READ);
                    for (UriPermission previous : folders) {
                        if (!tree.equals(previous.getUri())) {
                            resolver.releasePersistableUriPermission(previous.getUri(), READ);
                        }
                    }
                }
                runOnUiThread(() -> {
                    if (isFinishing() || isDestroyed()) return;
                    startActivity(game);
                    finish();
                });
            } catch (IOException | SecurityException | IllegalArgumentException error) {
                Log.w("Reel", "Cannot use game data folder", error);
                runOnUiThread(() -> prompt(true));
            }
        }, "reel-documents").start();
    }

    private Intent prepareGame(Uri tree) throws IOException {
        HashMap<String, Long> volumes = new HashMap<>();
        try (BufferedReader list = new BufferedReader(new InputStreamReader(
                getAssets().open("reel.volumes"), StandardCharsets.UTF_8))) {
            for (String line; (line = list.readLine()) != null;) {
                int space = line.indexOf(' ');
                volumes.put(line.substring(0, space), Long.parseLong(line.substring(space + 1)));
            }
        }
        Intent game = new Intent(this, Player.class);
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(
                tree, DocumentsContract.getTreeDocumentId(tree));
        String[] columns = { Document.COLUMN_DISPLAY_NAME, Document.COLUMN_DOCUMENT_ID, Document.COLUMN_SIZE };
        try (Cursor files = getContentResolver().query(children, columns, null, null, null)) {
            if (files == null) throw new IOException("Cannot list game data");
            while (!volumes.isEmpty() && files.moveToNext()) {
                String name = files.getString(0);
                Long size = volumes.get(name);
                if (size == null || files.getLong(2) != size) continue;
                Uri uri = DocumentsContract.buildDocumentUriUsingTree(tree, files.getString(1));
                game.putExtra(name, uri.toString());
                volumes.remove(name);
            }
        }
        if (!volumes.isEmpty()) throw new IOException("Missing or different sizes: " + volumes.keySet());
        return game;
    }

    /** Only the private player can receive the validated document URIs. */
    public static final class Player extends NativeActivity {
        public int openReelVolume(String name) throws IOException {
            Uri uri = Uri.parse(getIntent().getStringExtra(name));
            ContentResolver resolver = getContentResolver();
            try (ParcelFileDescriptor file = resolver.openFileDescriptor(uri, "r")) {
                if (file == null || file.getStatSize() < 0) {
                    throw new IOException("Select a local, seekable copy of " + name);
                }
                return file.detachFd();
            }
        }
    }
}
