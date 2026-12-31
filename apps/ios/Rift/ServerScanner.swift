#if RIFT_ONLINE
@preconcurrency import AVFoundation
import ImageIO
import PhotosUI
import SwiftUI
import Vision

/// Only the local SDK accepts server links. Never create a URL from scanner output.
struct ServerScanner: View {
    let onLink: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var phase
    @State private var permission = AVCaptureDevice.authorizationStatus(for: .video)
    @State private var photo: PhotosPickerItem?
    @State private var reading = false
    @State private var finished = false
    @State private var unavailable = AVCaptureDevice.default(for: .video) == nil
    @State private var error = ""

    var body: some View {
        NavigationStack {
            VStack(spacing: 16) {
                Group {
                    if reading {
                        ProgressView("正在本机识别…")
                    } else if unavailable || permission == .denied || permission == .restricted {
                        ContentUnavailableView("相机不可用", systemImage: "camera",
                            description: Text("可以从图片识别，或返回粘贴完整链接。"))
                    } else if permission == .authorized && phase == .active {
                        ScannerPreview(found: receive, failed: { unavailable = true })
                    } else {
                        ProgressView()
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(Color.secondary.opacity(0.08))
                .clipShape(RoundedRectangle(cornerRadius: 18))
                Text(error.isEmpty ? "将管理员提供的 Reign 二维码放在画面中央" : error)
                    .font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
                PhotosPicker(selection: $photo, matching: .images) {
                    Label("从图片识别", systemImage: "photo").frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .accessibilityIdentifier("reign.scan.photo")
                .disabled(reading)
            }
            .padding()
            .navigationTitle("扫码添加服务器")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { finished = true; dismiss() }
                        .accessibilityIdentifier("reign.scan.cancel")
                }
            }
            .task(id: phase) {
                guard !unavailable && phase == .active else { return }
                if AVCaptureDevice.authorizationStatus(for: .video) == .notDetermined {
                    _ = await AVCaptureDevice.requestAccess(for: .video)
                }
                permission = AVCaptureDevice.authorizationStatus(for: .video)
            }
            .task(id: photo) {
                guard let photo else { return }
                reading = true
                defer { reading = false; self.photo = nil }
                guard let data = try? await photo.loadTransferable(type: Data.self),
                      let raw = await Task.detached(priority: .userInitiated, operation: {
                          Self.readCode(data)
                      }).value else {
                    error = "请选择一张只有一个清晰二维码的图片。"
                    return
                }
                guard !Task.isCancelled else { return }
                reading = false
                receive(raw)
            }
        }
    }

    private func receive(_ raw: String) {
        guard !finished && !reading else { return }
        finished = true
        dismiss()
        onLink(raw)
    }

    nonisolated private static func readCode(_ data: Data) -> String? {
        guard data.count <= 32 * 1024 * 1024,
              let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 2048
        ]
        guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else { return nil }
        let request = VNDetectBarcodesRequest()
        request.symbologies = [.qr]
        do { try VNImageRequestHandler(cgImage: image, options: [:]).perform([request]) }
        catch { return nil }
        guard let results = request.results, results.count == 1 else { return nil }
        return results[0].payloadStringValue
    }
}

private struct ScannerPreview: UIViewRepresentable {
    let found: (String) -> Void
    let failed: () -> Void

    func makeUIView(context: Context) -> Preview {
        let view = Preview()
        view.start(found, failed)
        return view
    }

    func updateUIView(_ uiView: Preview, context: Context) {}
    static func dismantleUIView(_ uiView: Preview, coordinator: ()) { uiView.stop() }

    final class Preview: UIView, @preconcurrency AVCaptureMetadataOutputObjectsDelegate {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        private let session = AVCaptureSession()
        private let queue = DispatchQueue(label: "org.ropensource.rift.scanner")
        private var receive: ((String) -> Void)?
        private var preview: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }

        func start(_ found: @escaping (String) -> Void, _ failed: @escaping () -> Void) {
            let output = AVCaptureMetadataOutput()
            guard let camera = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: camera), session.canAddInput(input) else {
                DispatchQueue.main.async { failed() }
                return
            }
            session.addInput(input)
            guard session.canAddOutput(output) else { DispatchQueue.main.async { failed() }; return }
            session.addOutput(output)
            guard output.availableMetadataObjectTypes.contains(.qr) else {
                DispatchQueue.main.async { failed() }
                return
            }
            receive = found
            output.metadataObjectTypes = [.qr]
            output.setMetadataObjectsDelegate(self, queue: .main)
            preview.videoGravity = .resizeAspectFill
            preview.session = session
            queue.async { [session] in session.startRunning() }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            let angle: CGFloat
            switch window?.windowScene?.interfaceOrientation {
            case .landscapeLeft: angle = 0
            case .landscapeRight: angle = 180
            case .portraitUpsideDown: angle = 270
            default: angle = 90
            }
            if let c = preview.connection, c.isVideoRotationAngleSupported(angle) {
                c.videoRotationAngle = angle
            }
        }

        func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput codes: [AVMetadataObject],
                            from connection: AVCaptureConnection) {
            guard let found = receive, window != nil, codes.count == 1,
                  let raw = (codes.first as? AVMetadataMachineReadableCodeObject)?.stringValue else { return }
            stop()
            found(raw)
        }

        func stop() {
            receive = nil
            queue.async { [session] in if session.isRunning { session.stopRunning() } }
        }
    }
}
#endif
