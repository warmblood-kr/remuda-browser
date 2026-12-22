package dev.remuda.browser;

import android.app.Activity;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.view.Gravity;
import android.view.View;
import android.webkit.CookieManager;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.PopupWindow;

import java.io.ByteArrayInputStream;
import java.util.HashMap;
import java.util.Map;

/** A document surface whose URL and resource policy are supplied by the Browser. */
final class DocumentWebView extends WebView {
    private final long id;
    private final String page;
    private final View anchor;
    private final PopupWindow surface;
    private final int[] screenPosition = new int[2];
    private final Map<String, String> headers = new HashMap<>();
    private boolean failed;

    DocumentWebView(Activity activity, long id, String page, String policy, String interactions,
                    boolean diagram, boolean externalAssets) {
        super(activity);
        this.id = id;
        this.page = page;
        anchor = activity.getWindow().getDecorView();
        // NativeActivity gives its window surface to GPUI. Use a child window
        // so Android can composite the WebView over that surface.
        surface = new PopupWindow(this, 0, 0, false);
        surface.setAnimationStyle(0);
        surface.setInputMethodMode(PopupWindow.INPUT_METHOD_NOT_NEEDED);
        if (Build.VERSION.SDK_INT >= 29) {
            surface.setIsLaidOutInScreen(true);
        }
        headers.put("Content-Security-Policy", policy);
        headers.put("X-Content-Type-Options", "nosniff");
        headers.put("Cache-Control", "no-store");
        headers.put("X-DNS-Prefetch-Control", "off");
        headers.put("Referrer-Policy", "no-referrer");
        setBackgroundColor(Color.TRANSPARENT);
        getSettings().setAllowFileAccess(false);
        getSettings().setAllowContentAccess(false);
        CookieManager.getInstance().setAcceptThirdPartyCookies(this, false);
        // The response CSP governs document scripts. The viewer injects its own
        // interactions even for script-free Markdown.
        getSettings().setJavaScriptEnabled(true);
        if (diagram) {
            // Only app-generated diagram pages have this one-way bridge.
            addJavascriptInterface(new DiagramResult(), "remudaDiagram");
        }
        getSettings().setDomStorageEnabled(false);
        getSettings().setJavaScriptCanOpenWindowsAutomatically(false);
        getSettings().setBuiltInZoomControls(true);
        getSettings().setDisplayZoomControls(false);
        setWebViewClient(new WebViewClient() {
            @Override public WebResourceResponse shouldInterceptRequest(
                    WebView view, WebResourceRequest request) {
                String method = request.getMethod();
                if (!method.equals("GET") && !method.equals("HEAD")) return response(null, null);
                Uri url = request.getUrl();
                String host = url.getHost();
                if (externalAssets && !request.isForMainFrame() && "https".equals(url.getScheme())
                        && host != null && !host.endsWith(".invalid") && url.getUserInfo() == null) {
                    // Let the WebView apply CSP and fetch network subresources itself.
                    return null;
                }
                String[] type = new String[1];
                byte[] bytes = nativeResource(id, url.toString(), method.equals("HEAD"), type);
                return response(bytes, type[0]);
            }

            @Override public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                return !nativeNavigate(id, request.getUrl().toString(),
                        request.isForMainFrame() && request.hasGesture());
            }

            @Override public void onReceivedError(WebView view, WebResourceRequest request,
                    WebResourceError error) {
                if (request.isForMainFrame()) failed = true;
            }

            @Override public void onPageFinished(WebView view, String url) {
                if (!failed && page.equals(url)) {
                    view.evaluateJavascript(interactions, null);
                    nativeLoaded(id, url);
                }
            }
        });
    }

    private final class DiagramResult {
        @JavascriptInterface
        public void submit(String result) {
            nativeDiagramResult(id, result);
        }
    }

    private static native void nativeDiagramResult(long id, String result);

    void open() {
        loadUrl(page);
    }

    void frame(float x, float y, float width, float height) {
        float density = getResources().getDisplayMetrics().density;
        int left = Math.round(x * density);
        int top = Math.round(y * density);
        if (Build.VERSION.SDK_INT >= 29) {
            anchor.getLocationOnScreen(screenPosition);
            left += screenPosition[0];
            top += screenPosition[1];
        }
        int pixelWidth = Math.round(width * density);
        int pixelHeight = Math.round(height * density);
        if (surface.isShowing()) {
            surface.update(left, top, pixelWidth, pixelHeight);
        } else {
            surface.setWidth(pixelWidth);
            surface.setHeight(pixelHeight);
            surface.showAtLocation(anchor, Gravity.LEFT | Gravity.TOP, left, top);
        }
    }

    void hide() {
        surface.dismiss();
    }

    void close() {
        hide();
        stopLoading();
        destroy();
    }

    private WebResourceResponse response(byte[] bytes, String type) {
        if (bytes == null || type == null) {
            return new WebResourceResponse("text/plain", "UTF-8", 404, "Not Found",
                    headers, new ByteArrayInputStream(new byte[0]));
        }
        String mime = type.split(";", 2)[0];
        String encoding = mime.startsWith("text/") || mime.equals("application/javascript")
                ? "UTF-8" : null;
        return new WebResourceResponse(mime, encoding, 200, "OK",
                headers, new ByteArrayInputStream(bytes));
    }

    private static native byte[] nativeResource(long id, String url, boolean head, String[] mime);
    private static native boolean nativeNavigate(long id, String url, boolean gesture);
    private static native void nativeLoaded(long id, String url);
}
