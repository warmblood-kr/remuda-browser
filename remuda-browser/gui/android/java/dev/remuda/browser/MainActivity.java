package dev.remuda.browser;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Rect;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.print.PrintManager;
import android.view.View;
import android.webkit.MimeTypeMap;
import android.view.WindowInsets;
import android.view.inputmethod.InputMethodManager;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;
import android.widget.Toast;
import dev.gpui.mobile.GpuiInputActivity;
import java.io.IOException;
import java.io.OutputStream;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import java.util.function.Consumer;

/** Device services for the shared Rust Browser. */
public final class MainActivity extends GpuiInputActivity {
    private static final int CREATE_DOCUMENT = 4291;
    private static final String ATTENTION_CHANNEL = "remuda-attention";
    private static final String REPLIES_CHANNEL = "remuda-replies";
    private boolean notificationPermissionAsked;
    private static final class DocumentSave {
        final byte[] bytes;
        final String mime;
        final boolean open;

        DocumentSave(byte[] bytes, String mime, boolean open) {
            this.bytes = bytes;
            this.mime = mime;
            this.open = open;
        }
    }

    private DocumentSave pendingSave;
    private PairingStore credentials;
    private OnBackInvokedCallback backCallback;
    private boolean keyboardVisible;
    private final Map<Long, DocumentWebView> documents = new HashMap<>();

    @Override protected void onCreate(Bundle state) {
        credentials = new PairingStore(this);
        super.onCreate(state);
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((view, insets) -> {
            reportInsets(view, insets);
            return view.onApplyWindowInsets(insets);
        });
        decor.requestApplyInsets();
        if (Build.VERSION.SDK_INT >= 33) {
            backCallback = this::handleBack;
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, backCallback);
        }
        openLink(getIntent());
    }

    public void scanInvitation() {
        runOnUiThread(() -> {
            if (!isFinishing()) startActivity(new Intent(this, InvitationScannerActivity.class));
        });
    }

    public void enableNotifications() {
        runOnUiThread(() -> {
            if (Build.VERSION.SDK_INT >= 33 && !notificationPermissionAsked
                    && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED) {
                notificationPermissionAsked = true;
                requestPermissions(new String[] {Manifest.permission.POST_NOTIFICATIONS}, 4292);
            }
        });
    }

    public void showNotification(String eventId, String title, String body, boolean sound) {
        runOnUiThread(() -> {
            NotificationManager manager = getSystemService(NotificationManager.class);
            if (manager == null || !manager.areNotificationsEnabled()) return;
            String channelId = sound ? ATTENTION_CHANNEL : REPLIES_CHANNEL;
            NotificationChannel channel = new NotificationChannel(channelId,
                    sound ? "Responses and sound alerts" : "Silent chat replies",
                    sound ? NotificationManager.IMPORTANCE_HIGH : NotificationManager.IMPORTANCE_LOW);
            manager.createNotificationChannel(channel);
            Intent open = new Intent(this, MainActivity.class);
            open.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            open.setData(new Uri.Builder().scheme("remuda-notification")
                    .authority("event").appendPath(eventId).build());
            PendingIntent activate = PendingIntent.getActivity(
                    this, 0, open, PendingIntent.FLAG_IMMUTABLE);
            Notification notification = new Notification.Builder(this, channelId)
                    .setSmallIcon(getApplicationInfo().icon)
                    .setContentTitle(title)
                    .setContentText(body)
                    .setStyle(new Notification.BigTextStyle().bigText(body))
                    .setVisibility(Notification.VISIBILITY_PRIVATE)
                    .setContentIntent(activate)
                    .setAutoCancel(true)
                    .build();
            manager.notify(eventId, 1, notification);
        });
    }

    private void reportInsets(View decor, WindowInsets insets) {
        float density = getResources().getDisplayMetrics().density;
        if (Build.VERSION.SDK_INT >= 30) {
            android.graphics.Insets bars = insets.getInsetsIgnoringVisibility(
                    WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            keyboardVisible = insets.isVisible(WindowInsets.Type.ime());
            int imeBottom = insets.getInsets(WindowInsets.Type.ime()).bottom;
            // Use the full window's bottom as the origin for the inset. The rendering
            // surface may already have resized, depending on the Android version.
            float keyboardTop = imeBottom > bars.bottom
                    ? (getWindowManager().getCurrentWindowMetrics().getBounds().height()
                            - imeBottom) / density : -1;
            nativeInsets(bars.left / density, bars.top / density,
                    bars.right / density, bars.bottom / density, keyboardTop);
        } else {
            reportLegacyInsets(decor, insets, density);
        }
    }

    // Android 8–10 do not expose typed system-bar or IME insets.
    @SuppressWarnings("deprecation")
    private void reportLegacyInsets(View decor, WindowInsets insets, float density) {
        float keyboardTop = -1;
        keyboardVisible = insets.getSystemWindowInsetBottom() > insets.getStableInsetBottom();
        if (keyboardVisible) {
            Rect visible = new Rect();
            decor.getWindowVisibleDisplayFrame(visible);
            int[] origin = new int[2];
            decor.getLocationOnScreen(origin);
            keyboardTop = (visible.bottom - origin[1]) / density;
        }
        nativeInsets(insets.getStableInsetLeft() / density,
                insets.getStableInsetTop() / density,
                insets.getStableInsetRight() / density,
                insets.getStableInsetBottom() / density, keyboardTop);
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        openLink(intent);
    }

    private static void openLink(Intent intent) {
        Uri uri = intent == null ? null : intent.getData();
        if (uri == null) return;
        if ("remuda-browser".equals(uri.getScheme()) && "pair".equals(uri.getHost())) {
            nativeOpenLink(uri.toString());
        } else if ("remuda-notification".equals(uri.getScheme()) && "event".equals(uri.getHost())
                && uri.getPathSegments().size() == 1) {
            nativeNotificationActivate(uri.getLastPathSegment());
            intent.setData(null);
        }
    }

    public byte[] readCredential(String account) throws Exception {
        return credentials.read(account);
    }

    public void writeCredential(String account, byte[] bytes) throws Exception {
        credentials.write(account, bytes);
    }

    public void removeCredential(String account) throws Exception {
        credentials.remove(account);
    }

    public String legacyProfile() {
        return credentials.legacyProfile();
    }

    public byte[] legacyKey() throws Exception {
        return credentials.legacyKey();
    }

    public void saveDocument(String name, byte[] bytes, boolean open) {
        runOnUiThread(() -> {
            int dot = name.lastIndexOf('.');
            String extension = dot < 0 ? "" : name.substring(dot + 1).toLowerCase(Locale.ROOT);
            String knownMime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension);
            String mime = knownMime == null ? "application/octet-stream" : knownMime;
            pendingSave = new DocumentSave(bytes, mime, open);
            Intent chooser = new Intent(Intent.ACTION_CREATE_DOCUMENT);
            chooser.addCategory(Intent.CATEGORY_OPENABLE);
            chooser.setType(mime);
            chooser.putExtra(Intent.EXTRA_TITLE, name);
            try {
                startActivityForResult(chooser, CREATE_DOCUMENT);
            } catch (RuntimeException error) {
                pendingSave = null;
                nativeSaveResult(false, "Could not open the save dialog: " + error);
            }
        });
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request != CREATE_DOCUMENT) return;
        DocumentSave save = pendingSave;
        pendingSave = null;
        Uri target = data == null ? null : data.getData();
        if (result != RESULT_OK || target == null || save == null) {
            nativeSaveResult(false, null);
            return;
        }
        new Thread(() -> {
            try (OutputStream file = getContentResolver().openOutputStream(target, "wt")) {
                if (file == null) throw new IOException("Could not open the selected file");
                file.write(save.bytes);
            } catch (IOException | RuntimeException error) {
                nativeSaveResult(false, "Could not save document: " + error);
                return;
            }
            if (save.open) {
                runOnUiThread(() -> openSavedDocument(target, save.mime));
            } else {
                nativeSaveResult(true, null);
            }
        }, "Remuda document save").start();
    }

    private void openSavedDocument(Uri target, String mime) {
        Intent intent = new Intent(Intent.ACTION_VIEW).setDataAndType(target, mime);
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        try {
            startActivity(intent);
            nativeSaveResult(true, null);
        } catch (ActivityNotFoundException | SecurityException error) {
            nativeSaveResult(true, "Saved the file. No app could open it.");
        }
    }

    public void openDocument(long id, String url, String policy, String interactions,
                             boolean diagram, boolean externalAssets) {
        runOnUiThread(() -> {
            DocumentWebView view = new DocumentWebView(
                    this, id, url, policy, interactions, diagram, externalAssets);
            documents.put(id, view);
            view.open();
        });
    }

    public void frameDocument(long id, float x, float y, float width, float height) {
        withDocument(id, view -> view.frame(x, y, width, height));
    }

    public void hideDocument(long id) {
        withDocument(id, DocumentWebView::hide);
    }

    public void printDocument(long id, String title) {
        withDocument(id, view -> {
            PrintManager printer = getSystemService(PrintManager.class);
            if (printer == null) {
                Toast.makeText(this, "Print options are unavailable", Toast.LENGTH_SHORT).show();
                return;
            }
            try {
                printer.print(title, view.createPrintDocumentAdapter(title), null);
            } catch (IllegalStateException | IllegalArgumentException error) {
                Toast.makeText(this, "Could not open the print dialog", Toast.LENGTH_SHORT).show();
            }
        });
    }

    public void evaluateDocument(long id, String script) {
        withDocument(id, view -> view.evaluateJavascript(script, null));
    }

    public void closeDocument(long id) {
        runOnUiThread(() -> {
            DocumentWebView view = documents.remove(id);
            if (view != null) view.close();
        });
    }

    private void withDocument(long id, Consumer<DocumentWebView> update) {
        runOnUiThread(() -> {
            DocumentWebView view = documents.get(id);
            if (view != null) update.accept(view);
        });
    }

    // Android 8–12 deliver the Back action through this override.
    @SuppressWarnings("deprecation")
    @Override public void onBackPressed() {
        handleBack();
    }

    private void handleBack() {
        View decor = getWindow().getDecorView();
        if (keyboardVisible) {
            if (Build.VERSION.SDK_INT >= 30 && decor.getWindowInsetsController() != null) {
                decor.getWindowInsetsController().hide(WindowInsets.Type.ime());
            } else {
                InputMethodManager keyboard = getSystemService(InputMethodManager.class);
                if (keyboard != null) {
                    keyboard.hideSoftInputFromWindow(decor.getWindowToken(), 0);
                }
            }
            return;
        }
        nativeBack();
    }

    @Override protected void onDestroy() {
        if (Build.VERSION.SDK_INT >= 33 && backCallback != null) {
            getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backCallback);
        }
        if (pendingSave != null) {
            pendingSave = null;
            nativeSaveResult(false, null);
        }
        for (DocumentWebView view : documents.values()) view.close();
        documents.clear();
        super.onDestroy();
    }

    private static native void nativeOpenLink(String url);
    private static native void nativeNotificationActivate(String eventId);
    private static native void nativeBack();
    private static native void nativeSaveResult(boolean saved, String error);
    private static native void nativeInsets(float left, float top, float right, float bottom,
            float keyboardTop);
}
