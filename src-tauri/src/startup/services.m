#import <CoreServices/CoreServices.h>
#import <Foundation/Foundation.h>
#import <ServiceManagement/ServiceManagement.h>
#import <SystemConfiguration/SystemConfiguration.h>
#include <stdio.h>

int mm_startup_status(void) {
    @autoreleasepool {
        switch (SMAppService.mainAppService.status) {
            case SMAppServiceStatusNotRegistered: return 0;
            case SMAppServiceStatusEnabled: return 1;
            case SMAppServiceStatusRequiresApproval: return 2;
            default: return -1;
        }
    }
}

bool mm_startup_set(bool enabled, char *message, size_t capacity) {
    @autoreleasepool {
        SMAppService *item = SMAppService.mainAppService;
        NSError *error = nil;
        BOOL success = enabled ? [item registerAndReturnError:&error]
                               : [item unregisterAndReturnError:&error];
        if (!success && error) {
            snprintf(message, capacity, "%s (%ld)", error.localizedDescription.UTF8String, (long)error.code);
        }
        return success;
    }
}

void mm_startup_open_settings(void) {
    [SMAppService openSystemSettingsLoginItems];
}

bool mm_agent_requires_approval(void) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:@"/Library/LaunchAgents/local.macmirror.desktop.boot.plist"];
        return [SMAppService statusForLegacyURL:url] == SMAppServiceStatusRequiresApproval;
    }
}

bool mm_launched_at_login(void) {
    NSAppleEventDescriptor *event = NSAppleEventManager.sharedAppleEventManager.currentAppleEvent;
    return event.eventID == kAEOpenApplication &&
           [event paramDescriptorForKeyword:keyAEPropData].enumCodeValue == keyAELaunchedAsLogInItem;
}

bool mm_console_has_user(void) {
    uid_t uid = 0;
    CFStringRef user = SCDynamicStoreCopyConsoleUser(NULL, &uid, NULL);
    if (!user) return false;
    bool loggedIn = uid != 0 && !CFEqual(user, CFSTR("loginwindow"));
    CFRelease(user);
    return loggedIn;
}
