package org.ropensource.rift

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import org.junit.Assert.assertEquals
import org.junit.Test

class ServerScannerTest {
    private fun roundTrip(unmodified: String) {
        val image = QRCodeWriter().encode(unmodified, BarcodeFormat.QR_CODE, 1024, 1024)
        val pixels = IntArray(image.width * image.height) { n ->
            if (image[n % image.width, n / image.width]) 0xff000000.toInt() else -1
        }
        assertEquals(unmodified, readQrPixels(image.width, image.height, pixels))
    }

    @Test fun preservesFingerprintAndDenseOpaqueContent() {
        roundTrip("route://[fd00::50]:8788#sha256=" + "cd".repeat(32))
        // Test QR transport only. Link structure and validity belong to the SDK.
        roundTrip("route://enc/v1/" + "aZ_-".repeat(536) + "#reign-v1=test&sha256=" + "fa".repeat(32))
    }
}
