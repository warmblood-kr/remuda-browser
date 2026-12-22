#import <Foundation/Foundation.h>
#import <TargetConditionals.h>
#import <UserNotifications/UserNotifications.h>
#if TARGET_OS_OSX
#import <AppKit/AppKit.h>
#endif
#include <stdbool.h>

extern void remuda_notification_activate(const char *event_id);

@interface RemudaNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>
@end

@implementation RemudaNotificationDelegate
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))completionHandler {
    UNNotificationPresentationOptions sound =
        notification.request.content.sound ? UNNotificationPresentationOptionSound : 0;
    if (@available(macOS 11.0, iOS 14.0, *)) {
        completionHandler(UNNotificationPresentationOptionBanner |
                          UNNotificationPresentationOptionList | sound);
    } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        completionHandler(UNNotificationPresentationOptionAlert | sound);
#pragma clang diagnostic pop
    }
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
didReceiveNotificationResponse:(UNNotificationResponse *)response
         withCompletionHandler:(void (^)(void))completionHandler {
    if ([response.actionIdentifier isEqualToString:UNNotificationDefaultActionIdentifier]) {
        remuda_notification_activate(response.notification.request.identifier.UTF8String);
    }
    completionHandler();
}
@end

bool remuda_notifications_available(void) {
    return NSBundle.mainBundle.bundleIdentifier != nil &&
        [NSBundle.mainBundle.bundlePath.pathExtension isEqualToString:@"app"];
}

static UNUserNotificationCenter *remuda_notification_center(void) {
    if (!remuda_notifications_available()) return nil;
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    static RemudaNotificationDelegate *delegate;
    if (center.delegate == nil) {
        if (delegate == nil) {
            delegate = [RemudaNotificationDelegate new];
        }
        center.delegate = delegate;
    }
    return center;
}

void remuda_notifications_initialize(void) {
    (void)remuda_notification_center();
}

#if TARGET_OS_IOS
void remuda_notifications_enable(void) {
    UNUserNotificationCenter *center = remuda_notification_center();
    [center requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
                           completionHandler:^(__unused BOOL granted, __unused NSError *error) {}];
}
#endif

static void remuda_submit_notification(UNUserNotificationCenter *center,
                                       NSString *eventID, NSString *title, NSString *body, bool sound,
                                       void (^completion)(NSError *)) {
    UNMutableNotificationContent *content = [UNMutableNotificationContent new];
    content.title = title;
    content.body = body;
    if (sound) content.sound = UNNotificationSound.defaultSound;
    UNNotificationRequest *request = [UNNotificationRequest
        requestWithIdentifier:eventID
        content:content
        trigger:nil];
    [center addNotificationRequest:request withCompletionHandler:completion];
}

void remuda_notifications_show(const char *event_id, const char *title, const char *body, bool sound) {
    UNUserNotificationCenter *center = remuda_notification_center();
    if (center == nil) return;
    remuda_submit_notification(center, [NSString stringWithUTF8String:event_id],
                               [NSString stringWithUTF8String:title],
                               [NSString stringWithUTF8String:body], sound, nil);
}

#if TARGET_OS_OSX
// These values are shared with the macOS notification adapter in Rust.
typedef enum {
    RemudaNotBundled = 0,
    RemudaAskPermission = 1,
    RemudaNotificationsOff = 2,
    RemudaBannersOff = 3,
    RemudaBannersOn = 4,
    RemudaTestSubmitted = 5,
    RemudaNotificationFailed = 6,
} RemudaNotificationResult;

static RemudaNotificationResult remuda_notification_status(UNNotificationSettings *settings) {
    switch (settings.authorizationStatus) {
        case UNAuthorizationStatusNotDetermined: return RemudaAskPermission;
        case UNAuthorizationStatusDenied: return RemudaNotificationsOff;
        default:
            return settings.alertSetting == UNNotificationSettingEnabled &&
                   settings.alertStyle != UNAlertStyleNone
                ? RemudaBannersOn : RemudaBannersOff;
    }
}

void remuda_macos_notification_action(bool requestPermission, const char *testID, void *context,
                                     void (*complete)(void *, int)) {
    UNUserNotificationCenter *center = remuda_notification_center();
    if (center == nil) {
        complete(context, RemudaNotBundled);
        return;
    }
    NSString *identifier = testID ? [NSString stringWithUTF8String:testID] : nil;
    void (^check)(UNNotificationSettings *) = ^(UNNotificationSettings *settings) {
        RemudaNotificationResult status = remuda_notification_status(settings);
        if (identifier == nil || status != RemudaBannersOn) {
            complete(context, status);
            return;
        }
        remuda_submit_notification(center, identifier, @"Remuda test notification", @"Open Remuda to view.", true,
            ^(NSError *error) {
                complete(context, error ? RemudaNotificationFailed : RemudaTestSubmitted);
            });
    };
    [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
        if (requestPermission && remuda_notification_status(settings) == RemudaAskPermission) {
            [center requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
                                  completionHandler:^(__unused BOOL granted, NSError *error) {
                if (error) {
                    complete(context, RemudaNotificationFailed);
                } else {
                    [center getNotificationSettingsWithCompletionHandler:check];
                }
            }];
        } else {
            check(settings);
        }
    }];
}

void remuda_macos_post_pairing(void *context, void (*complete)(void *, bool)) {
    UNUserNotificationCenter *center = remuda_notification_center();
    if (center == nil) {
        complete(context, false);
        return;
    }
    [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
        RemudaNotificationResult status = remuda_notification_status(settings);
        if (status != RemudaBannersOn &&
            (status != RemudaBannersOff || settings.notificationCenterSetting != UNNotificationSettingEnabled)) {
            complete(context, false);
            return;
        }
        remuda_submit_notification(center, NSUUID.UUID.UUIDString,
            @"Remuda Browser paired", @"The device accepted your cluster invitation.", false,
            ^(NSError *error) { complete(context, error == nil); });
    }];
}

bool remuda_macos_open_notification_settings(void) {
    NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
    NSURL *url = [NSURL URLWithString:@"x-apple.systempreferences:com.apple.Notifications-Settings.extension"];
    if ([workspace openURL:url]) return true;
    return [workspace openURL:[NSURL URLWithString:@"x-apple.systempreferences:com.apple.preference.notifications"]];
}
#endif
