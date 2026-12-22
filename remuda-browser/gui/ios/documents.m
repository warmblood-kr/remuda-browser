#import <UIKit/UIKit.h>

typedef void (*RemudaDocumentCompletion)(void *, bool);

@interface RemudaDocumentAction : NSObject <UIDocumentInteractionControllerDelegate, UIDocumentPickerDelegate>
@property(nonatomic, strong) UIDocumentInteractionController *interaction;
@property(nonatomic, assign) void *context;
@property(nonatomic, assign) RemudaDocumentCompletion completion;
- (void)finish:(bool)saved;
@end

// Keep the document interaction controller alive until UIKit finishes with it.
static RemudaDocumentAction *activeAction;

@implementation RemudaDocumentAction
- (void)finish:(bool)saved {
    RemudaDocumentCompletion completion = self.completion;
    void *context = self.context;
    self.completion = NULL;
    if (activeAction == self) {
        activeAction = nil;
    }
    if (completion != NULL) {
        completion(context, saved);
    }
}

- (void)documentPicker:(UIDocumentPickerViewController *)controller
    didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
    [self finish:urls.count != 0];
}

- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)controller {
    [self finish:false];
}

- (void)documentInteractionControllerDidDismissOpenInMenu:(UIDocumentInteractionController *)controller {
    // Retain the temporary export through UIKit's current hand-off.
    dispatch_async(dispatch_get_main_queue(), ^{
        [self finish:false];
    });
}
@end

bool remuda_ios_document_action(void *rawView, const char *path, bool open,
                                void *context, RemudaDocumentCompletion completion) {
    UIView *view = (__bridge UIView *)rawView;
    UIViewController *presenter = view.window.rootViewController;
    if (activeAction != nil || presenter == nil || presenter.presentedViewController != nil) {
        return false;
    }

    NSString *filename = [NSString stringWithUTF8String:path];
    if (filename == nil) {
        return false;
    }
    NSURL *url = [NSURL fileURLWithPath:filename];
    RemudaDocumentAction *action = [[RemudaDocumentAction alloc] init];
    action.context = context;
    action.completion = completion;
    activeAction = action;

    if (open) {
        action.interaction = [UIDocumentInteractionController interactionControllerWithURL:url];
        action.interaction.delegate = action;
        CGRect anchor = CGRectMake(CGRectGetMidX(view.bounds), CGRectGetMidY(view.bounds), 1, 1);
        if ([action.interaction presentOpenInMenuFromRect:anchor inView:view animated:YES]) {
            return true;
        }
        action.completion = NULL;
        activeAction = nil;
        return false;
    }

    UIDocumentPickerViewController *picker =
        [[UIDocumentPickerViewController alloc] initForExportingURLs:@[url] asCopy:YES];
    picker.delegate = action;
    [presenter presentViewController:picker animated:YES completion:nil];
    return true;
}
