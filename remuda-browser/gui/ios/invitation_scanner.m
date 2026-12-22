#import <AVFoundation/AVFoundation.h>
#import <UIKit/UIKit.h>

typedef bool (*RemudaQRResult)(const char *);

static void addGuideCorner(UIBezierPath *path, CGFloat x, CGFloat y, CGFloat dx, CGFloat dy) {
    [path moveToPoint:CGPointMake(x, y + dy)];
    [path addLineToPoint:CGPointMake(x, y)];
    [path addLineToPoint:CGPointMake(x + dx, y)];
}

@interface RemudaInvitationScanner : UIViewController <AVCaptureMetadataOutputObjectsDelegate>
@property(nonatomic) RemudaQRResult scanned;
@property(nonatomic, strong) AVCaptureSession *session;
@property(nonatomic, strong) AVCaptureVideoPreviewLayer *preview;
@property(nonatomic, strong) CAShapeLayer *guide;
@property(nonatomic, strong) CAShapeLayer *guideCorners;
@property(nonatomic, strong) UILabel *status;
@property(nonatomic, strong) UIButton *cancel;
@property(nonatomic, strong) dispatch_queue_t cameraQueue;
@property(nonatomic) bool accepted;
@end

@implementation RemudaInvitationScanner
- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.blackColor;
    self.session = [[AVCaptureSession alloc] init];
    self.cameraQueue = dispatch_queue_create("dev.remuda.browser.camera", DISPATCH_QUEUE_SERIAL);
    self.preview = [AVCaptureVideoPreviewLayer layerWithSession:self.session];
    self.preview.videoGravity = AVLayerVideoGravityResizeAspectFill;
    [self.view.layer addSublayer:self.preview];

    self.guide = [CAShapeLayer layer];
    self.guide.fillRule = kCAFillRuleEvenOdd;
    self.guide.fillColor = [UIColor.blackColor colorWithAlphaComponent:0.6].CGColor;
    self.guide.hidden = YES;
    self.guideCorners = [CAShapeLayer layer];
    self.guideCorners.fillColor = nil;
    self.guideCorners.strokeColor = UIColor.whiteColor.CGColor;
    self.guideCorners.lineWidth = 3;
    self.guideCorners.lineJoin = kCALineJoinRound;
    self.guideCorners.lineCap = kCALineCapRound;
    [self.guide addSublayer:self.guideCorners];
    [self.view.layer addSublayer:self.guide];

    self.status = [[UILabel alloc] init];
    self.status.text = @"Fit the Remuda invitation QR code inside the square.";
    self.status.textColor = UIColor.whiteColor;
    self.status.backgroundColor = [UIColor.blackColor colorWithAlphaComponent:0.75];
    self.status.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
    self.status.textAlignment = NSTextAlignmentCenter;
    self.status.numberOfLines = 0;
    self.status.translatesAutoresizingMaskIntoConstraints = NO;
    [self.view addSubview:self.status];

    UIButton *cancel = [UIButton buttonWithType:UIButtonTypeSystem];
    UIButtonConfiguration *button = UIButtonConfiguration.filledButtonConfiguration;
    button.title = @"Cancel";
    cancel.configuration = button;
    cancel.translatesAutoresizingMaskIntoConstraints = NO;
    [cancel addTarget:self action:@selector(cancelScan) forControlEvents:UIControlEventTouchUpInside];
    [self.view addSubview:cancel];
    self.cancel = cancel;
    UILayoutGuide *safe = self.view.safeAreaLayoutGuide;
    [NSLayoutConstraint activateConstraints:@[
        [self.status.topAnchor constraintEqualToAnchor:safe.topAnchor constant:16],
        [self.status.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:16],
        [self.status.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-16],
        [cancel.centerXAnchor constraintEqualToAnchor:safe.centerXAnchor],
        [cancel.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor constant:-16],
    ]];
}

- (void)layoutGuide {
    CGRect area = self.view.safeAreaLayoutGuide.layoutFrame;
    CGFloat top = CGRectGetMaxY(self.status.frame) + 16;
    CGFloat bottom = CGRectGetMinY(self.cancel.frame) - 16;
    CGFloat side = MIN(320, 0.72 * MIN(CGRectGetWidth(area), MAX(0, bottom - top)));
    CGRect square = CGRectMake(CGRectGetMidX(area) - side / 2,
                               (top + bottom - side) / 2, side, side);
    UIBezierPath *dim = [UIBezierPath bezierPathWithRect:self.view.bounds];
    [dim appendPath:[UIBezierPath bezierPathWithRect:square]];

    CGFloat arm = MIN(side / 5, 24);
    UIBezierPath *corners = [UIBezierPath bezierPath];
    addGuideCorner(corners, CGRectGetMinX(square), CGRectGetMinY(square), arm, arm);
    addGuideCorner(corners, CGRectGetMaxX(square), CGRectGetMinY(square), -arm, arm);
    addGuideCorner(corners, CGRectGetMinX(square), CGRectGetMaxY(square), arm, -arm);
    addGuideCorner(corners, CGRectGetMaxX(square), CGRectGetMaxY(square), -arm, -arm);

    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.guide.frame = self.view.bounds;
    self.guide.path = dim.CGPath;
    self.guideCorners.frame = self.guide.bounds;
    self.guideCorners.path = corners.CGPath;
    [CATransaction commit];
}

// Keep the capture preview aligned on iOS 15 and later.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    self.preview.frame = self.view.bounds;
    [self layoutGuide];
    AVCaptureConnection *connection = self.preview.connection;
    if (!connection.isVideoOrientationSupported) return;
    switch (self.view.window.windowScene.interfaceOrientation) {
        case UIInterfaceOrientationLandscapeLeft:
            connection.videoOrientation = AVCaptureVideoOrientationLandscapeLeft;
            break;
        case UIInterfaceOrientationLandscapeRight:
            connection.videoOrientation = AVCaptureVideoOrientationLandscapeRight;
            break;
        case UIInterfaceOrientationPortraitUpsideDown:
            connection.videoOrientation = AVCaptureVideoOrientationPortraitUpsideDown;
            break;
        default:
            connection.videoOrientation = AVCaptureVideoOrientationPortrait;
    }
}

#pragma clang diagnostic pop

- (void)viewDidAppear:(BOOL)animated {
    [super viewDidAppear:animated];
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL allowed) {
        dispatch_async(dispatch_get_main_queue(), ^{
            if (self.view.window == nil || self.isBeingDismissed) return;
            if (allowed) {
                [self startCamera];
            } else {
                self.status.text = @"Allow camera access in Settings to scan an invitation.";
            }
        });
    }];
}

- (void)viewWillDisappear:(BOOL)animated {
    [super viewWillDisappear:animated];
    self.guide.hidden = YES;
    dispatch_async(self.cameraQueue, ^{
        [self.session stopRunning];
    });
}

- (void)startCamera {
    dispatch_async(self.cameraQueue, ^{
        AVCaptureSession *session = self.session;
        if (session.inputs.count == 0) {
            AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
            AVCaptureDeviceInput *input = device == nil ? nil
                : [AVCaptureDeviceInput deviceInputWithDevice:device error:NULL];
            AVCaptureMetadataOutput *output = [[AVCaptureMetadataOutput alloc] init];
            if (input == nil || ![session canAddInput:input]) {
                [self cameraUnavailable];
                return;
            }
            [session beginConfiguration];
            [session addInput:input];
            if (![session canAddOutput:output]) {
                [session removeInput:input];
                [session commitConfiguration];
                [self cameraUnavailable];
                return;
            }
            [session addOutput:output];
            if (![output.availableMetadataObjectTypes containsObject:AVMetadataObjectTypeQRCode]) {
                [session removeOutput:output];
                [session removeInput:input];
                [session commitConfiguration];
                [self cameraUnavailable];
                return;
            }
            [output setMetadataObjectsDelegate:self queue:dispatch_get_main_queue()];
            output.metadataObjectTypes = @[AVMetadataObjectTypeQRCode];
            [session commitConfiguration];
        }
        [session startRunning];
        BOOL running = session.isRunning;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!self.isBeingDismissed && self.view.window != nil) {
                self.guide.hidden = !running;
                [self.view setNeedsLayout];
            }
        });
    });
}

- (void)cameraUnavailable {
    dispatch_async(dispatch_get_main_queue(), ^{
        self.status.text = @"The camera is unavailable. You can paste the invitation instead.";
    });
}

- (void)cancelScan {
    [self dismissViewControllerAnimated:YES completion:nil];
}

- (void)captureOutput:(AVCaptureMetadataOutput *)output
    didOutputMetadataObjects:(NSArray<__kindof AVMetadataObject *> *)objects
    fromConnection:(AVCaptureConnection *)connection {
    if (self.accepted || self.isBeingDismissed || self.view.window == nil) return;
    for (AVMetadataObject *object in objects) {
        if (![object isKindOfClass:AVMetadataMachineReadableCodeObject.class]) continue;
        const char *value = ((AVMetadataMachineReadableCodeObject *)object).stringValue.UTF8String;
        if (value == NULL) continue;
        if (self.scanned(value)) {
            self.accepted = true;
            [self dismissViewControllerAnimated:YES completion:nil];
            return;
        }
        self.status.text = @"This QR code is not a valid Remuda invitation.";
    }
}
@end

bool remuda_ios_scan_invitation(void *rawView, RemudaQRResult scanned) {
    UIView *view = (__bridge UIView *)rawView;
    UIViewController *presenter = view.window.rootViewController;
    if (presenter == nil || presenter.presentedViewController != nil) return false;
    RemudaInvitationScanner *scanner = [[RemudaInvitationScanner alloc] init];
    scanner.scanned = scanned;
    scanner.modalPresentationStyle = UIModalPresentationFullScreen;
    [presenter presentViewController:scanner animated:YES completion:nil];
    return true;
}
