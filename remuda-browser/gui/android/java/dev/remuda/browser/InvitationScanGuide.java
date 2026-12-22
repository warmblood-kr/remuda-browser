package dev.remuda.browser;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.view.View;

/** Draws the aiming guide over the preview surface. */
final class InvitationScanGuide extends View {
    private final Paint dim = new Paint();
    private final Paint border = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path corners = new Path();
    private final RectF square = new RectF();
    private final float density;

    InvitationScanGuide(Context context) {
        super(context);
        density = getResources().getDisplayMetrics().density;
        dim.setColor(0x99000000);
        border.setColor(Color.WHITE);
        border.setStyle(Paint.Style.STROKE);
        border.setStrokeCap(Paint.Cap.ROUND);
        border.setStrokeJoin(Paint.Join.ROUND);
        border.setStrokeWidth(3 * density);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        setVisibility(INVISIBLE);
    }

    @Override protected void onSizeChanged(int width, int height, int oldWidth, int oldHeight) {
        float side = Math.min(0.72f * Math.min(width, height), 320 * density);
        float left = (width - side) / 2;
        float top = (height - side) / 2;
        square.set(left, top, left + side, top + side);
        float arm = Math.min(side / 5, 24 * density);
        corners.reset();
        corner(square.left, square.top, arm, arm);
        corner(square.right, square.top, -arm, arm);
        corner(square.left, square.bottom, arm, -arm);
        corner(square.right, square.bottom, -arm, -arm);
    }

    private void corner(float x, float y, float dx, float dy) {
        corners.moveTo(x, y + dy);
        corners.lineTo(x, y);
        corners.lineTo(x + dx, y);
    }

    @Override protected void onDraw(Canvas canvas) {
        int saved = canvas.save();
        canvas.clipOutRect(square);
        canvas.drawRect(0, 0, getWidth(), getHeight(), dim);
        canvas.restoreToCount(saved);
        canvas.drawPath(corners, border);
    }
}
