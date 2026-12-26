#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <IOKit/hidsystem/IOHIDLib.h>
#include <Security/Authorization.h>
#include <Security/AuthorizationTags.h>
#include <CoreGraphics/CoreGraphics.h>
#ifdef HAS_SCREENCAPTUREKIT
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#endif
#include <dlfcn.h>
#include <atomic>
#include <cstring>
#include <memory>
#include <vector>
#include <map>
#include <set>
#include <mutex>
#include <string>

extern "C" void RustOnMacLocalExitAndLockHotkey();

extern "C" bool CanUseNewApiForScreenCaptureCheck() {
    #ifdef NO_InputMonitoringAuthStatus
    return false;
    #else
    NSOperatingSystemVersion version = [[NSProcessInfo processInfo] operatingSystemVersion];
    return version.majorVersion >= 11;
    #endif
}

extern "C" uint32_t majorVersion() {
    NSOperatingSystemVersion version = [[NSProcessInfo processInfo] operatingSystemVersion];
    return version.majorVersion;
}

extern "C" bool IsCanScreenRecording(bool prompt) {
    #ifdef NO_InputMonitoringAuthStatus
    return false;
    #else
    bool res = CGPreflightScreenCaptureAccess();
    if (!res && prompt) {
        CGRequestScreenCaptureAccess();
    }
    return res;
    #endif
}

// https://github.com/codebytere/node-mac-permissions/blob/main/permissions.mm

extern "C" bool InputMonitoringAuthStatus(bool prompt) {
    #ifdef NO_InputMonitoringAuthStatus
    return true;
    #else
    if (floor(NSAppKitVersionNumber) >= NSAppKitVersionNumber10_15) {
        IOHIDAccessType theType = IOHIDCheckAccess(kIOHIDRequestTypeListenEvent);
        NSLog(@"IOHIDCheckAccess = %d, kIOHIDAccessTypeGranted = %d", theType, kIOHIDAccessTypeGranted);
        switch (theType) {
            case kIOHIDAccessTypeGranted:
                return true;
                break;
            case kIOHIDAccessTypeDenied: {
                if (prompt) {
                    NSString *urlString = @"x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";
                    [[NSWorkspace sharedWorkspace] openURL:[NSURL URLWithString:urlString]];
                }
                break;
            }
            case kIOHIDAccessTypeUnknown: {
                if (prompt) {
                    bool result = IOHIDRequestAccess(kIOHIDRequestTypeListenEvent);
                    NSLog(@"IOHIDRequestAccess result = %d", result);
                }
                break;
            }
            default:
                break;
        }
    } else {
        return true;
    }
    return false;
    #endif
}

extern "C" bool Elevate(char* process, char** args) {
    AuthorizationRef authRef;
    OSStatus status;

    status = AuthorizationCreate(NULL, kAuthorizationEmptyEnvironment,
                                kAuthorizationFlagDefaults, &authRef);
    if (status != errAuthorizationSuccess) {
        printf("Failed to create AuthorizationRef\n");
        return false;
    }

    AuthorizationItem authItem = {kAuthorizationRightExecute, 0, NULL, 0};
    AuthorizationRights authRights = {1, &authItem};
    AuthorizationFlags flags = kAuthorizationFlagDefaults |
                                kAuthorizationFlagInteractionAllowed |
                                kAuthorizationFlagPreAuthorize |
                                kAuthorizationFlagExtendRights;
    status = AuthorizationCopyRights(authRef, &authRights, kAuthorizationEmptyEnvironment, flags, NULL);
    if (status != errAuthorizationSuccess) {
        printf("Failed to authorize\n");
        return false;
    }

    if (process != NULL) {
        FILE *pipe = NULL;
        status = AuthorizationExecuteWithPrivileges(authRef, process, kAuthorizationFlagDefaults, args, &pipe);
        if (status != errAuthorizationSuccess) {
            printf("Failed to run as root\n");
            AuthorizationFree(authRef, kAuthorizationFlagDefaults);
            return false;
        }
    }

    AuthorizationFree(authRef, kAuthorizationFlagDefaults);
    return true;
}

extern "C" bool MacCheckAdminAuthorization() {
    return Elevate(NULL, NULL);
}

// https://gist.github.com/briankc/025415e25900750f402235dbf1b74e42
extern "C" float BackingScaleFactor(uint32_t display) {
    @autoreleasepool {
        NSArray<NSScreen *> *screens = [NSScreen screens];
        for (NSScreen *screen in screens) {
            NSDictionary *deviceDescription = [screen deviceDescription];
            NSNumber *screenNumber = [deviceDescription objectForKey:@"NSScreenNumber"];
            CGDirectDisplayID screenDisplayID = [screenNumber unsignedIntValue];
            if (screenDisplayID == display) {
                return [screen backingScaleFactor];
            }
        }
        return 1;
    }
}

size_t bitDepth(CGDisplayModeRef mode) {
    size_t depth = 0;
    CFStringRef pixelEncoding = CGDisplayModeCopyPixelEncoding(mode);
    if (kCFCompareEqualTo == CFStringCompare(pixelEncoding, CFSTR(kIO32BitFloatPixels), kCFCompareCaseInsensitive)) {
        depth = 96;
    } else if (kCFCompareEqualTo == CFStringCompare(pixelEncoding, CFSTR(kIO64BitDirectPixels), kCFCompareCaseInsensitive)) {
        depth = 64;
    } else if (kCFCompareEqualTo == CFStringCompare(pixelEncoding, CFSTR(kIO16BitFloatPixels), kCFCompareCaseInsensitive)) {
        depth = 48;
    } else if (kCFCompareEqualTo == CFStringCompare(pixelEncoding, CFSTR(IO32BitDirectPixels), kCFCompareCaseInsensitive)) {
        depth = 32;
    } else if (kCFCompareEqualTo == CFStringCompare(pixelEncoding, CFSTR(kIO30BitDirectPixels), kCFCompareCaseInsensitive)) {
        depth = 30;
    } else if (kCFCompareEqualTo == CFStringCompare(pixelEncoding, CFSTR(IO16BitDirectPixels), kCFCompareCaseInsensitive)) {
        depth = 16;
    } else if (kCFCompareEqualTo == CFStringCompare(pixelEncoding, CFSTR(IO8BitIndexedPixels), kCFCompareCaseInsensitive)) {
        depth = 8;
    }
    CFRelease(pixelEncoding);
    return depth;
}

static bool isHiDPIMode(CGDisplayModeRef mode) {
    return CGDisplayModeGetPixelWidth(mode) > CGDisplayModeGetWidth(mode);
}

CFArrayRef getAllModes(CGDirectDisplayID display) {
    CFMutableDictionaryRef options = CFDictionaryCreateMutable(
        kCFAllocatorDefault,
        0,
        &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks);
    CFDictionarySetValue(options, kCGDisplayShowDuplicateLowResolutionModes, kCFBooleanTrue);
    CFArrayRef allModes = CGDisplayCopyAllDisplayModes(display, options);
    CFRelease(options);
    return allModes;
}

extern "C" bool MacGetModeNum(CGDirectDisplayID display, uint32_t *numModes) {
    CFArrayRef allModes = getAllModes(display);
    if (allModes == NULL) {
        return false;
    }
    *numModes = CFArrayGetCount(allModes);
    CFRelease(allModes);
    return true;
}

extern "C" bool MacGetModes(CGDirectDisplayID display, uint32_t *widths, uint32_t *heights, bool *hidpis, uint32_t max, uint32_t *numModes) {
    CGDisplayModeRef currentMode = CGDisplayCopyDisplayMode(display);
    if (currentMode == NULL) {
        return false;
    }
    CFArrayRef allModes = getAllModes(display);
    if (allModes == NULL) {
        CGDisplayModeRelease(currentMode);
        return false;
    }
    uint32_t allModeCount = CFArrayGetCount(allModes);
    uint32_t realNum = 0;
    for (uint32_t i = 0; i < allModeCount && realNum < max; i++) {
        CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(allModes, i);
        if (CGDisplayModeGetRefreshRate(currentMode) == CGDisplayModeGetRefreshRate(mode) &&
            bitDepth(currentMode) == bitDepth(mode)) {
            widths[realNum] = (uint32_t)CGDisplayModeGetWidth(mode);
            heights[realNum] = (uint32_t)CGDisplayModeGetHeight(mode);
            hidpis[realNum] = isHiDPIMode(mode);
            realNum++;
        }
    }
    *numModes = realNum;
    CGDisplayModeRelease(currentMode);
    CFRelease(allModes);
    return true;
}

extern "C" bool MacGetMode(CGDirectDisplayID display, uint32_t *width, uint32_t *height) {
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display);
    if (mode == NULL) {
        return false;
    }
    *width = (uint32_t)CGDisplayModeGetWidth(mode);
    *height = (uint32_t)CGDisplayModeGetHeight(mode);
    CGDisplayModeRelease(mode);
    return true;
}

static bool setDisplayToMode(CGDirectDisplayID display, CGDisplayModeRef mode) {
    CGError rc;
    CGDisplayConfigRef config;
    rc = CGBeginDisplayConfiguration(&config);
    if (rc != kCGErrorSuccess) {
        return false;
    }
    rc = CGConfigureDisplayWithDisplayMode(config, display, mode, NULL);
    if (rc != kCGErrorSuccess) {
        return false;
    }
    rc = CGCompleteDisplayConfiguration(config, kCGConfigureForSession);
    if (rc != kCGErrorSuccess) {
        return false;
    }
    return true;
}

extern "C" bool MacSetMode(CGDirectDisplayID display, uint32_t width, uint32_t height, bool tryHiDPI)
{
    bool ret = false;
    CGDisplayModeRef currentMode = CGDisplayCopyDisplayMode(display);
    if (currentMode == NULL) {
        return ret;
    }
    CFArrayRef allModes = getAllModes(display);

    if (allModes == NULL) {
        CGDisplayModeRelease(currentMode);
        return ret;
    }
    int numModes = CFArrayGetCount(allModes);
    CGDisplayModeRef preferredHiDPIMode = NULL;
    CGDisplayModeRef fallbackMode = NULL;
    for (int i = 0; i < numModes; i++) {
        CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(allModes, i);
        if (width == CGDisplayModeGetWidth(mode) &&
            height == CGDisplayModeGetHeight(mode) &&
            CGDisplayModeGetRefreshRate(currentMode) == CGDisplayModeGetRefreshRate(mode) &&
            bitDepth(currentMode) == bitDepth(mode)) {

            if (isHiDPIMode(mode)) {
                preferredHiDPIMode = mode;
                break;
            } else {
                fallbackMode = mode;
                if (!tryHiDPI) {
                    break;
                }
            }
        }
    }

    if (preferredHiDPIMode) {
        ret = setDisplayToMode(display, preferredHiDPIMode);
    } else if (fallbackMode) {
        ret = setDisplayToMode(display, fallbackMode);
    }

    CGDisplayModeRelease(currentMode);
    CFRelease(allModes);
    return ret;
}

// ============================================================================
// macOS Stretched Privacy Wallpaper Overlay + ScreenCaptureKit Exclusion +
// Physical HID Emergency Exit & Lock Screen Hotkey
// ============================================================================

static CFMachPortRef g_eventTap = NULL;
static CFRunLoopSourceRef g_runLoopSource = NULL;
static std::mutex g_privacyModeMutex;
static std::atomic<bool> g_privacyModeActive{false};

// Overlay NSWindows (owned on main queue under manual retain-release)
static NSMutableArray<NSWindow *> *g_overlayWindows = nil;
static NSMutableArray<NSImageView *> *g_overlayImageViews = nil;
static NSImage *g_currentWallpaperImage = nil;

static std::mutex g_overlayWindowIdsMutex;
static std::set<uint32_t> g_overlayWindowIDs;
static std::atomic<uint32_t> g_lowestOverlayWindowID{0};

// Physical-host emergency exit-and-lock hotkey configuration
static std::atomic<bool> g_hotkeyEnabled{false};
static std::atomic<bool> g_hotkeyActiveSessions{false};
static std::atomic<bool> g_hotkeyCtrl{false};
static std::atomic<bool> g_hotkeyAlt{false};
static std::atomic<bool> g_hotkeyShift{false};
static std::atomic<bool> g_hotkeyMeta{false};
static std::atomic<int32_t> g_hotkeyKeycode{-1};
static std::atomic<uint32_t> g_physModMask{0}; // bit0=ctrl, bit1=alt, bit2=shift, bit3=meta

// Event source user data injected by enigo for remote input
static const int64_t ENIGO_INPUT_EXTRA_VALUE = 100;

extern "C" void MacLockScreenImmediate() {
    void *handle = dlopen("/System/Library/PrivateFrameworks/login.framework/Versions/Current/login", RTLD_LAZY);
    if (handle != NULL) {
        typedef void (*SACLockScreenImmediateFn)(void);
        SACLockScreenImmediateFn fn = (SACLockScreenImmediateFn)dlsym(handle, "SACLockScreenImmediate");
        if (fn != NULL) {
            fn();
            return;
        }
    }
    // Legacy fallback
    NSTask *task = [[NSTask alloc] init];
    [task setLaunchPath:@"/System/Library/CoreServices/Menu Extras/User.menu/Contents/Resources/CGSession"];
    [task setArguments:@[@"-suspend"]];
    @try {
        [task launch];
    } @catch (NSException *exception) {
    }
    [task release];
}

static void RunOnMainThreadSync(void (^block)(void)) {
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_sync(dispatch_get_main_queue(), block);
    }
}

static void UpdateTrackedPhysicalModifiers(CGEventType type, CGEventRef event) {
    CGEventFlags flags = CGEventGetFlags(event);
    uint32_t mask = 0;
    if ((flags & kCGEventFlagMaskControl) != 0) mask |= 1u;
    if ((flags & kCGEventFlagMaskAlternate) != 0) mask |= 2u;
    if ((flags & kCGEventFlagMaskShift) != 0) mask |= 4u;
    if ((flags & kCGEventFlagMaskCommand) != 0) mask |= 8u;
    if (type == kCGEventFlagsChanged || type == kCGEventKeyDown || type == kCGEventKeyUp) {
        g_physModMask.store(mask, std::memory_order_release);
    }
}

static bool MatchesConfiguredExitHotkey(CGEventRef event) {
    if (!g_hotkeyEnabled.load(std::memory_order_acquire)) {
        return false;
    }
    if (!g_privacyModeActive.load(std::memory_order_acquire) &&
        !g_hotkeyActiveSessions.load(std::memory_order_acquire)) {
        return false;
    }
    int32_t targetKey = g_hotkeyKeycode.load(std::memory_order_acquire);
    if (targetKey < 0) {
        return false;
    }
    int64_t kc = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    if ((int32_t)kc != targetKey) {
        return false;
    }
    CGEventFlags flags = CGEventGetFlags(event);
    uint32_t tracked = g_physModMask.load(std::memory_order_acquire);
    bool ctrl = ((flags & kCGEventFlagMaskControl) != 0) || ((tracked & 1u) != 0);
    bool alt = ((flags & kCGEventFlagMaskAlternate) != 0) || ((tracked & 2u) != 0);
    bool shift = ((flags & kCGEventFlagMaskShift) != 0) || ((tracked & 4u) != 0);
    bool meta = ((flags & kCGEventFlagMaskCommand) != 0) || ((tracked & 8u) != 0);

    return ctrl == g_hotkeyCtrl.load(std::memory_order_acquire) &&
           alt == g_hotkeyAlt.load(std::memory_order_acquire) &&
           shift == g_hotkeyShift.load(std::memory_order_acquire) &&
           meta == g_hotkeyMeta.load(std::memory_order_acquire);
}

CGEventRef MyEventTapCallback(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *refcon) {
    (void)proxy;
    (void)refcon;

    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        if (g_eventTap) {
            CGEventTapEnable(g_eventTap, true);
        }
        return event;
    }

    // Always allow remote control input injected by enigo without triggering local emergency hotkey.
    int64_t userData = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (userData == ENIGO_INPUT_EXTRA_VALUE) {
        return event;
    }

    bool isPhysicalHID =
        (CGEventGetIntegerValueField(event, kCGEventSourceStateID) == kCGEventSourceStateHIDSystemState);
    if (isPhysicalHID) {
        UpdateTrackedPhysicalModifiers(type, event);
        if (type == kCGEventKeyDown) {
            int64_t autorepeat = CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat);
            if (autorepeat == 0 && MatchesConfiguredExitHotkey(event)) {
                RustOnMacLocalExitAndLockHotkey();
                return NULL;
            }
        }
        if (g_privacyModeActive.load(std::memory_order_acquire)) {
            return NULL;
        }
    }

    return event;
}

static bool EnsureEventTapOnMainThread(bool shouldBeActive) {
    __block bool ok = true;
    RunOnMainThreadSync(^{
        if (shouldBeActive) {
            if (g_eventTap != NULL) {
                CGEventTapEnable(g_eventTap, true);
                ok = true;
                return;
            }
            CGEventMask eventMask =
                ((CGEventMask)1 << kCGEventKeyDown) |
                ((CGEventMask)1 << kCGEventKeyUp) |
                ((CGEventMask)1 << kCGEventFlagsChanged) |
                ((CGEventMask)1 << kCGEventLeftMouseDown) |
                ((CGEventMask)1 << kCGEventLeftMouseUp) |
                ((CGEventMask)1 << kCGEventRightMouseDown) |
                ((CGEventMask)1 << kCGEventRightMouseUp) |
                ((CGEventMask)1 << kCGEventOtherMouseDown) |
                ((CGEventMask)1 << kCGEventOtherMouseUp) |
                ((CGEventMask)1 << kCGEventLeftMouseDragged) |
                ((CGEventMask)1 << kCGEventRightMouseDragged) |
                ((CGEventMask)1 << kCGEventOtherMouseDragged) |
                ((CGEventMask)1 << kCGEventMouseMoved) |
                ((CGEventMask)1 << kCGEventScrollWheel);

            g_eventTap = CGEventTapCreate(
                kCGHIDEventTap,
                kCGHeadInsertEventTap,
                kCGEventTapOptionDefault,
                eventMask,
                MyEventTapCallback,
                NULL);
            if (g_eventTap != NULL) {
                g_runLoopSource = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, g_eventTap, 0);
                CFRunLoopAddSource(CFRunLoopGetMain(), g_runLoopSource, kCFRunLoopCommonModes);
                CGEventTapEnable(g_eventTap, true);
                ok = true;
            } else {
                NSLog(@"MacPrivacyMode: Failed to create CGEventTap (Accessibility permission required).");
                ok = false;
            }
        } else {
            if (g_eventTap != NULL) {
                CGEventTapEnable(g_eventTap, false);
                if (g_runLoopSource != NULL) {
                    CFRunLoopRemoveSource(CFRunLoopGetMain(), g_runLoopSource, kCFRunLoopCommonModes);
                    CFRelease(g_runLoopSource);
                    g_runLoopSource = NULL;
                }
                CFRelease(g_eventTap);
                g_eventTap = NULL;
            }
            g_physModMask.store(0, std::memory_order_release);
            ok = true;
        }
    });
    return ok;
}

static NSImage* CreateNSImageFromBgra(const uint8_t *bgra, uint32_t w, uint32_t h) {
    if (bgra == NULL || w == 0 || h == 0) {
        return nil;
    }
    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    if (cs == NULL) {
        return nil;
    }
    CGContextRef ctx = CGBitmapContextCreate(
        (void *)bgra,
        w,
        h,
        8,
        (size_t)w * 4,
        cs,
        kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little);
    CGColorSpaceRelease(cs);
    if (ctx == NULL) {
        return nil;
    }
    CGImageRef cgImg = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if (cgImg == NULL) {
        return nil;
    }
    NSImage *nsImg = [[NSImage alloc] initWithCGImage:cgImg size:NSMakeSize(w, h)];
    CGImageRelease(cgImg);
    return nsImg; // retained (+1)
}

static NSImage* LoadWallpaperNSImage(
    const char *wallpaper_path_utf8,
    const uint8_t *fallback_bgra,
    uint32_t fallback_w,
    uint32_t fallback_h
) {
    if (wallpaper_path_utf8 != NULL && wallpaper_path_utf8[0] != '\0') {
        NSString *nsPath = [NSString stringWithUTF8String:wallpaper_path_utf8];
        if (nsPath != nil && [[NSFileManager defaultManager] fileExistsAtPath:nsPath]) {
            NSImage *loaded = [[NSImage alloc] initWithContentsOfFile:nsPath];
            if (loaded != nil && [loaded isValid]) {
                return loaded; // retained (+1)
            }
            if (loaded != nil) {
                [loaded release];
            }
        }
    }
    return CreateNSImageFromBgra(fallback_bgra, fallback_w, fallback_h); // retained (+1)
}

static void DestroyOverlayWindowsOnMainThread() {
    RunOnMainThreadSync(^{
        @autoreleasepool {
            if (g_overlayWindows != nil) {
                for (NSWindow *win in g_overlayWindows) {
                    [win orderOut:nil];
                    [win close];
                }
                [g_overlayWindows removeAllObjects];
            }
            if (g_overlayImageViews != nil) {
                [g_overlayImageViews removeAllObjects];
            }
            {
                std::lock_guard<std::mutex> wl(g_overlayWindowIdsMutex);
                g_overlayWindowIDs.clear();
                g_lowestOverlayWindowID.store(0, std::memory_order_release);
            }
        }
    });
}

static bool RebuildOverlayWindowsOnMainThread() {
    __block bool ok = false;
    RunOnMainThreadSync(^{
        @autoreleasepool {
            [NSApplication sharedApplication];
            if (g_overlayWindows == nil) {
                g_overlayWindows = [[NSMutableArray alloc] init];
            } else {
                for (NSWindow *win in g_overlayWindows) {
                    [win orderOut:nil];
                    [win close];
                }
                [g_overlayWindows removeAllObjects];
            }
            if (g_overlayImageViews == nil) {
                g_overlayImageViews = [[NSMutableArray alloc] init];
            } else {
                [g_overlayImageViews removeAllObjects];
            }

            NSArray<NSScreen *> *screens = [NSScreen screens];
            if (screens == nil || [screens count] == 0) {
                ok = false;
                return;
            }

            std::set<uint32_t> newIds;
            uint32_t minId = 0;

            for (NSScreen *screen in screens) {
                NSRect frame = [screen frame];
                NSWindow *win = [[NSWindow alloc]
                    initWithContentRect:frame
                              styleMask:NSWindowStyleMaskBorderless
                                backing:NSBackingStoreBuffered
                                  defer:NO];
                [win setReleasedWhenClosed:NO];
                [win setFrame:frame display:YES];
                [win setLevel:CGShieldingWindowLevel()];
                [win setOpaque:YES];
                [win setHasShadow:NO];
                [win setBackgroundColor:[NSColor blackColor]];
                [win setIgnoresMouseEvents:YES];
                [win setCollectionBehavior:(
                    NSWindowCollectionBehaviorCanJoinAllSpaces |
                    NSWindowCollectionBehaviorStationary |
                    NSWindowCollectionBehaviorFullScreenAuxiliary |
                    NSWindowCollectionBehaviorIgnoresCycle)];

                NSRect contentBounds = [[win contentView] bounds];
                NSImageView *imgView = [[NSImageView alloc] initWithFrame:contentBounds];
                [imgView setAutoresizingMask:(NSViewWidthSizable | NSViewHeightSizable)];
                // Stretch mode across the entire physical display
                [imgView setImageScaling:NSImageScaleAxesIndependently];
                if (g_currentWallpaperImage != nil) {
                    [imgView setImage:g_currentWallpaperImage];
                }
                [[win contentView] addSubview:imgView];
                [win orderFrontRegardless];

                NSInteger wnum = [win windowNumber];
                if (wnum > 0) {
                    uint32_t wid = (uint32_t)wnum;
                    newIds.insert(wid);
                    if (minId == 0 || wid < minId) {
                        minId = wid;
                    }
                }

                [g_overlayWindows addObject:win];
                [g_overlayImageViews addObject:imgView];
                [imgView release];
                [win release];
            }

            {
                std::lock_guard<std::mutex> wl(g_overlayWindowIdsMutex);
                g_overlayWindowIDs = std::move(newIds);
                g_lowestOverlayWindowID.store(minId, std::memory_order_release);
            }
            ok = ([g_overlayWindows count] > 0);
        }
    });
    return ok;
}

static void DisplayReconfigurationCallback(CGDirectDisplayID display, CGDisplayChangeSummaryFlags flags, void *userInfo) {
    (void)display;
    (void)userInfo;
    if (flags & kCGDisplayBeginConfigurationFlag) {
        return;
    }
    if (!g_privacyModeActive.load(std::memory_order_acquire)) {
        return;
    }
    if (flags & (kCGDisplayAddFlag | kCGDisplayRemoveFlag | kCGDisplaySetModeFlag | kCGDisplayMovedFlag)) {
        dispatch_async(dispatch_get_main_queue(), ^{
            if (g_privacyModeActive.load(std::memory_order_acquire)) {
                RebuildOverlayWindowsOnMainThread();
            }
        });
    }
}

extern "C" void MacReloadPrivacyWallpaper(const char *wallpaper_path_utf8) {
    if (wallpaper_path_utf8 == NULL || wallpaper_path_utf8[0] == '\0') {
        return;
    }
    std::string pathCopy(wallpaper_path_utf8);
    RunOnMainThreadSync(^{
        @autoreleasepool {
            NSImage *newImg = LoadWallpaperNSImage(pathCopy.c_str(), NULL, 0, 0);
            if (newImg != nil) {
                if (g_currentWallpaperImage != nil) {
                    [g_currentWallpaperImage release];
                }
                g_currentWallpaperImage = newImg;
                if (g_overlayImageViews != nil) {
                    for (NSImageView *iv in g_overlayImageViews) {
                        [iv setImage:g_currentWallpaperImage];
                        [iv setNeedsDisplay:YES];
                    }
                }
            }
        }
    });
}

extern "C" void MacConfigureLocalExitHotkey(
    bool enabled,
    bool ctrl,
    bool alt,
    bool shift,
    bool meta,
    int32_t mac_keycode,
    bool has_active_sessions
) {
    g_hotkeyEnabled.store(enabled, std::memory_order_release);
    g_hotkeyCtrl.store(ctrl, std::memory_order_release);
    g_hotkeyAlt.store(alt, std::memory_order_release);
    g_hotkeyShift.store(shift, std::memory_order_release);
    g_hotkeyMeta.store(meta, std::memory_order_release);
    g_hotkeyKeycode.store(mac_keycode, std::memory_order_release);
    g_hotkeyActiveSessions.store(has_active_sessions, std::memory_order_release);

    bool needTap = g_privacyModeActive.load(std::memory_order_acquire) ||
                   (enabled && has_active_sessions && mac_keycode >= 0);
    EnsureEventTapOnMainThread(needTap);
}

extern "C" bool MacIsPrivacyOverlayActive() {
    return g_privacyModeActive.load(std::memory_order_acquire) &&
           (g_lowestOverlayWindowID.load(std::memory_order_acquire) > 0);
}

extern "C" bool MacSetPrivacyModeWithWallpaper(
    bool on,
    const char *wallpaper_path_utf8,
    const uint8_t *fallback_bgra,
    uint32_t fallback_w,
    uint32_t fallback_h
) {
    std::lock_guard<std::mutex> lock(g_privacyModeMutex);
    if (on) {
        if (g_privacyModeActive.load(std::memory_order_acquire)) {
            return true;
        }
        if (!EnsureEventTapOnMainThread(true)) {
            return false;
        }
        RunOnMainThreadSync(^{
            @autoreleasepool {
                NSImage *img = LoadWallpaperNSImage(wallpaper_path_utf8, fallback_bgra, fallback_w, fallback_h);
                if (img != nil) {
                    if (g_currentWallpaperImage != nil) {
                        [g_currentWallpaperImage release];
                    }
                    g_currentWallpaperImage = img;
                }
            }
        });
        if (!RebuildOverlayWindowsOnMainThread()) {
            bool keepPassiveTap = g_hotkeyEnabled.load(std::memory_order_acquire) &&
                                  g_hotkeyActiveSessions.load(std::memory_order_acquire);
            EnsureEventTapOnMainThread(keepPassiveTap);
            return false;
        }
        CGDisplayRegisterReconfigurationCallback(DisplayReconfigurationCallback, NULL);
        g_privacyModeActive.store(true, std::memory_order_release);
        return true;
    } else {
        if (!g_privacyModeActive.load(std::memory_order_acquire)) {
            return true;
        }
        g_privacyModeActive.store(false, std::memory_order_release);
        CGDisplayRemoveReconfigurationCallback(DisplayReconfigurationCallback, NULL);
        DestroyOverlayWindowsOnMainThread();
        // Safety net in case any legacy gamma ramp was ever altered
        CGDisplayRestoreColorSyncSettings();
        bool keepPassiveTap = g_hotkeyEnabled.load(std::memory_order_acquire) &&
                              g_hotkeyActiveSessions.load(std::memory_order_acquire);
        EnsureEventTapOnMainThread(keepPassiveTap);
        return true;
    }
}

extern "C" bool MacSetPrivacyMode(bool on) {
    return MacSetPrivacyModeWithWallpaper(on, NULL, NULL, 0, 0);
}

// ============================================================================
// Privacy Overlay-Excluding Screen Capturer (ScreenCaptureKit + BelowWindow Fallback)
// ============================================================================

struct MacPrivacyCapState {
    uint32_t displayId;
    uint32_t targetW;
    uint32_t targetH;
    std::mutex frameMutex;
    std::vector<uint8_t> latestBgra;
    uint64_t frameSeq;
    bool sckActive;
#ifdef HAS_SCREENCAPTUREKIT
    void *scStreamObj;
    void *scDelegateObj;
    dispatch_queue_t sampleQueue;
#endif
};

#ifdef HAS_SCREENCAPTUREKIT
API_AVAILABLE(macos(12.3))
@interface LaoluanPrivacySCDelegate : NSObject <SCStreamOutput> {
    MacPrivacyCapState *_state;
}
- (instancetype)initWithState:(MacPrivacyCapState *)state;
- (void)detachState;
@end

@implementation LaoluanPrivacySCDelegate
- (instancetype)initWithState:(MacPrivacyCapState *)state {
    self = [super init];
    if (self) {
        _state = state;
    }
    return self;
}

- (void)detachState {
    _state = NULL;
}

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
                   ofType:(SCStreamOutputType)type API_AVAILABLE(macos(12.3)) {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || sampleBuffer == NULL || !CMSampleBufferIsValid(sampleBuffer)) {
        return;
    }
    MacPrivacyCapState *st = _state;
    if (st == NULL) {
        return;
    }
    CVImageBufferRef pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (pixelBuffer == NULL) {
        return;
    }
    if (CVPixelBufferLockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return;
    }
    size_t w = CVPixelBufferGetWidth(pixelBuffer);
    size_t h = CVPixelBufferGetHeight(pixelBuffer);
    size_t bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer);
    const uint8_t *base = (const uint8_t *)CVPixelBufferGetBaseAddress(pixelBuffer);
    if (base != NULL && w == st->targetW && h == st->targetH) {
        size_t rowBytes = w * 4;
        std::lock_guard<std::mutex> lock(st->frameMutex);
        if (st->latestBgra.size() != rowBytes * h) {
            st->latestBgra.resize(rowBytes * h);
        }
        if (bytesPerRow == rowBytes) {
            std::memcpy(st->latestBgra.data(), base, rowBytes * h);
        } else {
            uint8_t *dst = st->latestBgra.data();
            for (size_t y = 0; y < h; y++) {
                std::memcpy(dst + y * rowBytes, base + y * bytesPerRow, rowBytes);
            }
        }
        st->frameSeq += 1;
    }
    CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
}
@end
#endif

typedef CGImageRef (*CGWindowListCreateImageFn)(
    CGRect screenBounds,
    CGWindowListOption listOption,
    CGWindowID windowID,
    CGWindowImageOption imageOption);

static bool CaptureBelowOverlayViaCoreGraphics(
    uint32_t displayId,
    uint32_t targetW,
    uint32_t targetH,
    uint8_t *outBgra,
    size_t outLen
) {
    if (outBgra == NULL || outLen < (size_t)targetW * (size_t)targetH * 4) {
        return false;
    }
    static CGWindowListCreateImageFn fn = NULL;
    static std::once_flag onceFlag;
    std::call_once(onceFlag, []() {
        fn = (CGWindowListCreateImageFn)dlsym(RTLD_DEFAULT, "CGWindowListCreateImage");
    });
    if (fn == NULL) {
        return false;
    }
    uint32_t targetDisp = displayId != 0 ? displayId : CGMainDisplayID();
    CGRect bounds = CGDisplayBounds(targetDisp);
    uint32_t lowestWid = g_lowestOverlayWindowID.load(std::memory_order_acquire);
    CGWindowListOption listOpt = lowestWid > 0
        ? kCGWindowListOptionOnScreenBelowWindow
        : kCGWindowListOptionOnScreenOnly;
    CGImageRef cgImg = fn(bounds, listOpt, (CGWindowID)lowestWid, kCGWindowImageBestResolution);
    if (cgImg == NULL) {
        return false;
    }
    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    if (cs == NULL) {
        CGImageRelease(cgImg);
        return false;
    }
    CGContextRef ctx = CGBitmapContextCreate(
        outBgra,
        targetW,
        targetH,
        8,
        (size_t)targetW * 4,
        cs,
        kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little);
    CGColorSpaceRelease(cs);
    if (ctx == NULL) {
        CGImageRelease(cgImg);
        return false;
    }
    CGContextDrawImage(ctx, CGRectMake(0, 0, targetW, targetH), cgImg);
    CGContextRelease(ctx);
    CGImageRelease(cgImg);
    return true;
}

#ifdef HAS_SCREENCAPTUREKIT
struct SckInitBridge {
    std::mutex mtx;
    bool abandoned = false;
    bool started = false;
    MacPrivacyCapState *state = NULL;
    uint32_t displayId = 0;
    uint32_t targetW = 0;
    uint32_t targetH = 0;
    void *streamObj = NULL;
    void *delegateObj = NULL;
    dispatch_queue_t sampleQueue = NULL;
    dispatch_semaphore_t sem = NULL;

    SckInitBridge(MacPrivacyCapState *st)
        : state(st),
          displayId(st->displayId),
          targetW(st->targetW),
          targetH(st->targetH),
          sem(dispatch_semaphore_create(0)) {}

    ~SckInitBridge() {
        if (sem != NULL) {
            dispatch_release(sem);
            sem = NULL;
        }
    }
};
#endif

extern "C" void* MacPrivacyCapturerCreate(uint32_t display_id, uint32_t target_w, uint32_t target_h) {
    if (target_w == 0 || target_h == 0) {
        return NULL;
    }
    MacPrivacyCapState *st = new MacPrivacyCapState();
    st->displayId = display_id != 0 ? display_id : CGMainDisplayID();
    st->targetW = target_w;
    st->targetH = target_h;
    st->frameSeq = 0;
    st->sckActive = false;
#ifdef HAS_SCREENCAPTUREKIT
    st->scStreamObj = NULL;
    st->scDelegateObj = NULL;
    st->sampleQueue = NULL;
    if (@available(macOS 12.3, *)) {
        std::set<uint32_t> overlayIds;
        {
            std::lock_guard<std::mutex> wl(g_overlayWindowIdsMutex);
            overlayIds = g_overlayWindowIDs;
        }
        std::shared_ptr<SckInitBridge> bridge = std::make_shared<SckInitBridge>(st);
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                   onScreenWindowsOnly:NO
                                                     completionHandler:^(SCShareableContent *content, NSError *error) {
            if (content != nil && error == nil) {
                SCDisplay *matchedDisplay = nil;
                for (SCDisplay *d in content.displays) {
                    if (d.displayID == bridge->displayId) {
                        matchedDisplay = d;
                        break;
                    }
                }
                if (matchedDisplay == nil && [content.displays count] > 0) {
                    matchedDisplay = content.displays[0];
                }
                if (matchedDisplay != nil) {
                    NSMutableArray<SCWindow *> *excluded = [NSMutableArray array];
                    for (SCWindow *w in content.windows) {
                        if (overlayIds.find((uint32_t)w.windowID) != overlayIds.end()) {
                            [excluded addObject:w];
                        }
                    }
                    SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:matchedDisplay
                                                                      excludingWindows:excluded];
                    SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
                    cfg.width = bridge->targetW;
                    cfg.height = bridge->targetH;
                    cfg.pixelFormat = kCVPixelFormatType_32BGRA;
                    cfg.showsCursor = YES;
                    cfg.minimumFrameInterval = CMTimeMake(1, 60);
                    cfg.queueDepth = 3;

                    MacPrivacyCapState *liveState = NULL;
                    {
                        std::lock_guard<std::mutex> lk(bridge->mtx);
                        if (!bridge->abandoned) {
                            liveState = bridge->state;
                        }
                    }
                    if (liveState != NULL) {
                        LaoluanPrivacySCDelegate *delegate = [[LaoluanPrivacySCDelegate alloc] initWithState:liveState];
                        dispatch_queue_t q = dispatch_queue_create("com.laoluandesk.privacy.sck", DISPATCH_QUEUE_SERIAL);
                        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:nil];
                        NSError *outErr = nil;
                        if ([stream addStreamOutput:delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:q error:&outErr]) {
                            [filter release];
                            [cfg release];
                            [stream startCaptureWithCompletionHandler:^(NSError *startErr) {
                                bool teardownLate = false;
                                {
                                    std::lock_guard<std::mutex> lk(bridge->mtx);
                                    if (!bridge->abandoned && startErr == nil) {
                                        bridge->streamObj = (void *)stream;
                                        bridge->delegateObj = (void *)delegate;
                                        bridge->sampleQueue = q;
                                        bridge->started = true;
                                    } else {
                                        teardownLate = true;
                                    }
                                }
                                if (teardownLate) {
                                    [delegate detachState];
                                    if (startErr == nil) {
                                        [stream stopCaptureWithCompletionHandler:^(NSError * _Nullable stopErr) {
                                            (void)stopErr;
                                            [stream release];
                                        }];
                                    } else {
                                        [stream release];
                                    }
                                    [delegate release];
                                    dispatch_release(q);
                                }
                                dispatch_semaphore_signal(bridge->sem);
                            }];
                            return;
                        }
                        [stream release];
                        [delegate release];
                        dispatch_release(q);
                    }
                    [filter release];
                    [cfg release];
                }
            }
            dispatch_semaphore_signal(bridge->sem);
        }];
        dispatch_semaphore_wait(bridge->sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1500 * NSEC_PER_MSEC)));
        {
            std::lock_guard<std::mutex> lk(bridge->mtx);
            bridge->abandoned = true;
            bridge->state = NULL;
            if (bridge->started) {
                st->scStreamObj = bridge->streamObj;
                st->scDelegateObj = bridge->delegateObj;
                st->sampleQueue = bridge->sampleQueue;
                st->sckActive = true;
            }
        }
    }
#endif
    return (void *)st;
}

extern "C" bool MacPrivacyCapturerNextFrame(
    void *handle,
    uint8_t *out_bgra,
    size_t out_len,
    uint64_t *last_seq
) {
    if (handle == NULL || out_bgra == NULL || last_seq == NULL) {
        return false;
    }
    MacPrivacyCapState *st = (MacPrivacyCapState *)handle;
    size_t needed = (size_t)st->targetW * (size_t)st->targetH * 4;
    if (out_len < needed) {
        return false;
    }
    if (st->sckActive) {
        std::lock_guard<std::mutex> lock(st->frameMutex);
        if (st->frameSeq > *last_seq && st->latestBgra.size() == needed) {
            std::memcpy(out_bgra, st->latestBgra.data(), needed);
            *last_seq = st->frameSeq;
            return true;
        }
        if (st->frameSeq > 0) {
            return false; // No new delta frame yet -> WouldBlock
        }
    }
    // Instant first frame or fallback on pre-12.3 Intel builds
    if (CaptureBelowOverlayViaCoreGraphics(st->displayId, st->targetW, st->targetH, out_bgra, out_len)) {
        *last_seq += 1;
        return true;
    }
    return false;
}

extern "C" void MacPrivacyCapturerDestroy(void *handle) {
    if (handle == NULL) {
        return;
    }
    MacPrivacyCapState *st = (MacPrivacyCapState *)handle;
#ifdef HAS_SCREENCAPTUREKIT
    if (@available(macOS 12.3, *)) {
        if (st->scDelegateObj != NULL) {
            LaoluanPrivacySCDelegate *del = (LaoluanPrivacySCDelegate *)st->scDelegateObj;
            [del detachState];
        }
        if (st->scStreamObj != NULL) {
            SCStream *stream = (SCStream *)st->scStreamObj;
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            dispatch_retain(sem);
            [stream stopCaptureWithCompletionHandler:^(NSError * _Nullable error) {
                (void)error;
                dispatch_semaphore_signal(sem);
                dispatch_release(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(500 * NSEC_PER_MSEC)));
            dispatch_release(sem);
            [stream release];
            st->scStreamObj = NULL;
        }
        if (st->scDelegateObj != NULL) {
            LaoluanPrivacySCDelegate *del = (LaoluanPrivacySCDelegate *)st->scDelegateObj;
            [del release];
            st->scDelegateObj = NULL;
        }
        if (st->sampleQueue != NULL) {
            dispatch_release(st->sampleQueue);
            st->sampleQueue = NULL;
        }
    }
#endif
    delete st;
}
