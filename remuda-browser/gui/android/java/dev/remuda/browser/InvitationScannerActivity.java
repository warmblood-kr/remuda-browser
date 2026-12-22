package dev.remuda.browser;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.hardware.Camera;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.IOException;
import java.util.List;

/** Streams preview frames to a local QR decoder while the scanner is visible. */
@SuppressWarnings("deprecation")
public final class InvitationScannerActivity extends Activity implements SurfaceHolder.Callback {
    private static final int CAMERA_REQUEST = 1;
    private final HandlerThread decoderThread = new HandlerThread("remuda-invitation-qr");
    private final InvitationQr decoderInput = new InvitationQr();
    private Handler decoder;
    private SurfaceView preview;
    private InvitationScanGuide guide;
    private TextView status;
    private Camera camera;
    private boolean resumed;

    @Override protected void onCreate(Bundle savedState) {
        super.onCreate(savedState);
        setTitle("Scan Remuda Invitation");
        decoderThread.start();
        decoder = new Handler(decoderThread.getLooper());

        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setBackgroundColor(Color.BLACK);

        status = new TextView(this);
        status.setTextColor(Color.WHITE);
        status.setTextSize(17);
        int padding = Math.round(16 * getResources().getDisplayMetrics().density);
        status.setPadding(padding, padding, padding, padding);
        status.setText("Fit the Remuda invitation QR code inside the square.");
        layout.addView(status);

        FrameLayout finder = new FrameLayout(this);
        preview = new SurfaceView(this);
        preview.getHolder().addCallback(this);
        finder.addView(preview, new FrameLayout.LayoutParams(-1, -1));
        guide = new InvitationScanGuide(this);
        finder.addView(guide, new FrameLayout.LayoutParams(-1, -1));
        layout.addView(finder, new LinearLayout.LayoutParams(-1, 0, 1));

        Button close = new Button(this);
        close.setText("Cancel");
        close.setOnClickListener(view -> finish());
        layout.addView(close);
        setContentView(layout);

        if (savedState == null && checkSelfPermission(Manifest.permission.CAMERA)
                != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.CAMERA}, CAMERA_REQUEST);
        }
    }

    @Override protected void onResume() {
        super.onResume();
        resumed = true;
        startCamera();
    }

    @Override protected void onPause() {
        resumed = false;
        stopCamera();
        super.onPause();
    }

    @Override protected void onDestroy() {
        decoderThread.quitSafely();
        super.onDestroy();
    }

    @Override public void onRequestPermissionsResult(int request, String[] permissions, int[] grants) {
        super.onRequestPermissionsResult(request, permissions, grants);
        if (request == CAMERA_REQUEST) {
            if (grants.length > 0 && grants[0] == PackageManager.PERMISSION_GRANTED) {
                startCamera();
            } else {
                status.setText("Allow camera access in Settings to scan an invitation.");
            }
        }
    }

    @Override public void surfaceCreated(SurfaceHolder holder) { startCamera(); }
    @Override public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {}
    @Override public void surfaceDestroyed(SurfaceHolder holder) { stopCamera(); }

    private void startCamera() {
        if (!resumed || camera != null || !preview.getHolder().getSurface().isValid()
                || checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            return;
        }
        try {
            Camera.CameraInfo info = new Camera.CameraInfo();
            camera = openCamera(info);
            Camera.Parameters settings = camera.getParameters();
            settings.setPreviewFormat(ImageFormat.NV21);
            List<String> focusModes = settings.getSupportedFocusModes();
            if (focusModes != null && focusModes.contains(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE)) {
                settings.setFocusMode(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE);
            }
            camera.setParameters(settings);
            int rotation = getWindowManager().getDefaultDisplay().getRotation();
            int degrees = rotation == Surface.ROTATION_90 ? 90 : rotation == Surface.ROTATION_180
                    ? 180 : rotation == Surface.ROTATION_270 ? 270 : 0;
            int orientation = info.facing == Camera.CameraInfo.CAMERA_FACING_FRONT
                    ? (360 - (info.orientation + degrees) % 360) % 360
                    : (info.orientation - degrees + 360) % 360;
            camera.setDisplayOrientation(orientation);
            camera.setPreviewDisplay(preview.getHolder());
            Camera.Size frame = camera.getParameters().getPreviewSize();
            camera.startPreview();
            guide.setVisibility(InvitationScanGuide.VISIBLE);
            requestFrame(camera, frame.width, frame.height);
        } catch (IOException | RuntimeException unavailable) {
            stopCamera();
            status.setText("The camera is unavailable. You can paste the invitation instead.");
        }
    }

    private static Camera openCamera(Camera.CameraInfo info) throws IOException {
        for (int index = 0; index < Camera.getNumberOfCameras(); index++) {
            Camera.getCameraInfo(index, info);
            if (info.facing == Camera.CameraInfo.CAMERA_FACING_BACK) return Camera.open(index);
        }
        if (Camera.getNumberOfCameras() == 0) throw new IOException("No camera");
        Camera.getCameraInfo(0, info);
        return Camera.open(0);
    }

    private void requestFrame(Camera source, int width, int height) {
        if (camera != source || isFinishing()) return;
        source.setOneShotPreviewCallback((data, activeCamera) ->
                decoder.post(() -> {
                    String value = decoderInput.decode(data, width, height);
                    runOnUiThread(() -> {
                        if (camera != activeCamera || isFinishing()) return;
                        if (value != null) {
                            if (nativeScannedInvitation(value)) {
                                finish();
                                return;
                            }
                            status.setText("This QR code is not a valid Remuda invitation.");
                        }
                        preview.postDelayed(() -> requestFrame(activeCamera, width, height), 125);
                    });
                }));
    }

    private void stopCamera() {
        Camera active = camera;
        camera = null;
        guide.setVisibility(InvitationScanGuide.INVISIBLE);
        if (active != null) {
            active.setPreviewCallback(null);
            active.release();
        }
    }

    private static native boolean nativeScannedInvitation(String value);
}
