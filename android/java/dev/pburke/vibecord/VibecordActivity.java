package dev.pburke.vibecord;

import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Looper;
import android.provider.OpenableColumns;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.util.Locale;
import org.rustwindowing.winit.WinitActivity;

public class VibecordActivity extends WinitActivity {
    private static final int REQ_PICK_FILE = 4102;
    private static final int MAX_UPLOAD_BYTES = 25 * 1024 * 1024;

    private static native void nativeAttachActivity(VibecordActivity activity);
    private static native void nativeDetachActivity();
    private static native void nativeOnFilePicked(
            String filename, String mime, byte[] bytes, String error);

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        nativeAttachActivity(this);
    }

    @Override
    protected void onDestroy() {
        nativeDetachActivity();
        super.onDestroy();
    }

    public void copyText(final String text) {
        if (text == null) {
            return;
        }
        Runnable work =
                () -> {
                    ClipboardManager cm = getSystemService(ClipboardManager.class);
                    if (cm != null) {
                        cm.setPrimaryClip(ClipData.newPlainText("Vibecord", text));
                    }
                };
        if (Looper.myLooper() == Looper.getMainLooper()) {
            work.run();
        } else {
            runOnUiThread(work);
        }
    }

    public String readText() {
        ClipboardManager cm = getSystemService(ClipboardManager.class);
        if (cm == null || !cm.hasPrimaryClip()) {
            return null;
        }
        ClipData clip = cm.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) {
            return null;
        }
        CharSequence cs = clip.getItemAt(0).coerceToText(this);
        return cs == null ? null : cs.toString();
    }

    public void pickFile(final String mimeType) {
        runOnUiThread(
                () -> {
                    try {
                        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                        intent.addCategory(Intent.CATEGORY_OPENABLE);
                        intent.setType(
                                (mimeType == null || mimeType.isEmpty()) ? "*/*" : mimeType);
                        startActivityForResult(intent, REQ_PICK_FILE);
                    } catch (Throwable err) {
                        nativeOnFilePicked(
                                null,
                                null,
                                null,
                                "Could not open file picker: " + err.getMessage());
                    }
                });
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode != REQ_PICK_FILE) {
            super.onActivityResult(requestCode, resultCode, data);
            return;
        }
        if (resultCode != RESULT_OK || data == null || data.getData() == null) {
            return;
        }
        final Uri uri = data.getData();
        new Thread(
                        () -> {
                            String filename = "upload.bin";
                            long knownSize = -1;
                            try (Cursor cursor =
                                    getContentResolver()
                                            .query(
                                                    uri,
                                                    new String[] {
                                                        OpenableColumns.DISPLAY_NAME,
                                                        OpenableColumns.SIZE
                                                    },
                                                    null,
                                                    null,
                                                    null)) {
                                if (cursor != null && cursor.moveToFirst()) {
                                    int nameCol =
                                            cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                                    if (nameCol >= 0 && !cursor.isNull(nameCol)) {
                                        String n = cursor.getString(nameCol);
                                        if (n != null && !n.isEmpty()) {
                                            filename = n;
                                        }
                                    }
                                    int sizeCol = cursor.getColumnIndex(OpenableColumns.SIZE);
                                    if (sizeCol >= 0 && !cursor.isNull(sizeCol)) {
                                        knownSize = cursor.getLong(sizeCol);
                                    }
                                }
                            } catch (Throwable ignored) {
                            }

                            String mime = null;
                            try {
                                mime = getContentResolver().getType(uri);
                            } catch (Throwable ignored) {
                            }
                            if (mime == null || mime.isEmpty()) {
                                mime = "application/octet-stream";
                            }

                            if (knownSize > MAX_UPLOAD_BYTES) {
                                String msg =
                                        String.format(
                                                Locale.US,
                                                "File too large (%.1f MiB) — max upload size is 25 MiB",
                                                knownSize / (1024.0 * 1024.0));
                                nativeOnFilePicked(filename, mime, null, msg);
                                return;
                            }

                            try (InputStream in = getContentResolver().openInputStream(uri)) {
                                if (in == null) {
                                    nativeOnFilePicked(
                                            filename, mime, null, "Could not read selected file");
                                    return;
                                }
                                ByteArrayOutputStream out =
                                        new ByteArrayOutputStream(
                                                knownSize > 0
                                                        ? (int) Math.min(knownSize, 262144)
                                                        : 65536);
                                byte[] buf = new byte[65536];
                                int total = 0;
                                int read;
                                while ((read = in.read(buf)) != -1) {
                                    total += read;
                                    if (total > MAX_UPLOAD_BYTES) {
                                        nativeOnFilePicked(
                                                filename,
                                                mime,
                                                null,
                                                "File too large — max upload size is 25 MiB");
                                        return;
                                    }
                                    out.write(buf, 0, read);
                                }
                                nativeOnFilePicked(filename, mime, out.toByteArray(), null);
                            } catch (Throwable err) {
                                nativeOnFilePicked(
                                        filename,
                                        mime,
                                        null,
                                        "Failed to read file: " + err.getMessage());
                            }
                        },
                        "vibecord-file-read")
                .start();
    }
}
