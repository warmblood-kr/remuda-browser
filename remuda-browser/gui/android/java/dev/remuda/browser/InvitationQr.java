package dev.remuda.browser;

import com.google.zxing.BinaryBitmap;
import com.google.zxing.PlanarYUVLuminanceSource;
import com.google.zxing.ReaderException;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;

final class InvitationQr {
    private final QRCodeReader reader = new QRCodeReader();

    String decode(byte[] data, int width, int height) {
        if (data == null || data.length < width * height) return null;
        try {
            PlanarYUVLuminanceSource source = new PlanarYUVLuminanceSource(
                    data, width, height, 0, 0, width, height, false);
            return reader.decode(new BinaryBitmap(new HybridBinarizer(source))).getText();
        } catch (ReaderException noCode) {
            return null;
        }
    }
}
