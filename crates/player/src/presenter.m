// The presenter: a plain AppKit window whose only content is an AVSampleBufferDisplayLayer.
// Decoded frames arrive as IOSurface-backed CVPixelBuffers straight from VideoToolbox (no copy) and are enqueued with
// their running time; the layer's control timebase follows the pipeline clock, so the layer presents each frame on its
// own at the right moment. AppKit owns the real main thread ([NSApp run]); nothing here calls gst_macos_main.
#import <AVFoundation/AVFoundation.h>
#import <Cocoa/Cocoa.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <VideoToolbox/VideoToolbox.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#import <CoreAudio/CoreAudio.h>
#include <dlfcn.h>
#include <malloc/malloc.h>
#include <stdatomic.h>

typedef void (*vf_event_fn)(int event, double value);
enum { VF_EV_CLOSE = 1, VF_EV_TOGGLE = 2, VF_EV_SEEK_BY = 3, VF_EV_QUIT = 4, VF_EV_LAUNCHED = 5, VF_EV_REOPEN = 6, VF_EV_SEARCH = 7, VF_EV_FEED = 9, VF_EV_HISTORY = 10, VF_EV_WATCH_LATER = 11,
       VF_EV_VIDEO_CLOSE = 12, VF_EV_VIDEO_VIEW = 13, VF_EV_MORE = 20 };
// Menu commands (the Playback menu and the video's context menu) go to the app as text, e.g. "set:quality=720".
typedef void (*vf_command_fn)(const char *cmd);
static vf_command_fn on_command;
void vf_set_command_handler(vf_command_fn f) { on_command = f; }

static NSWindow *win;
static AVSampleBufferDisplayLayer *avlayer;
static AVSampleBufferVideoRenderer *renderer;
static CMTimebaseRef timebase;
static CMVideoFormatDescriptionRef fmt;
static vf_event_fn on_event;
static BOOL shown_once;
static NSTextField *message;
static NSView *content;
static atomic_long m_total = -1, m_dropped = -1, m_optimized = -1;
static atomic_llong m_metrics_at;  // mach continuous time (ns) of the last metrics answer, 0 before the first
static atomic_int m_on_screen;     // the window's on-screen state, read on the main thread with the metrics
// Counts of the layers this video had before a replacement (vf_presenter_replace), so the counters keep growing.
static atomic_long m_base_total, m_base_dropped, m_base_optimized;
static atomic_int p_released;  // releases so far: a replacement asked for before a release is dropped
static atomic_int p_replaced;  // replacements done (or dropped) so far, for the thread that asked
static BOOL quitting;          // vf_app_quit was called: terminate without asking the controller again

// ---- The video window lives in the app process; the player process only renders.
// macOS gives the menu bar to the active app only when it is a regular app (Dock icon, menu bar). The player is an
// accessory process (it must not get a second Dock icon), so a window of its own left the menu bar to whichever app was
// active before (Finder). Instead the player puts its display layer into a Core Animation context of its own, and the
// app shows that context in its window with a CALayerHost: the window, its clicks and keys, the menu bar and the context
// menu all belong to the app, while decoding (and the memory it takes) stays in the player. CAContext and CALayerHost
// are not public API; Chrome and WebKit show out-of-process video the same way. When either is missing, the player
// falls back to a window of its own.
@protocol VFRemoteContext <NSObject>
+ (id)contextWithCGSConnection:(uint32_t)cid options:(NSDictionary *)options;
- (uint32_t)contextId;
- (void)setLayer:(CALayer *)layer;
@end
@protocol VFLayerHost <NSObject>
- (void)setContextId:(uint32_t)cid;
@end
static id<VFRemoteContext> remote_ctx;  // player: the context the app hosts
static CALayer *remote_root;  // player: its root layer; the display layer goes inside

// Player, main thread: make the context. Leaves remote_root nil when the system does not offer it.
static void remote_init(int w, int h) {
  Class cls = NSClassFromString(@"CAContext");
  uint32_t (*conn)(void) = (uint32_t (*)(void))dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
  if (!cls || !conn || !NSClassFromString(@"CALayerHost") || ![cls respondsToSelector:@selector(contextWithCGSConnection:options:)]) return;
  NSString *__unsafe_unretained *filter = (NSString *__unsafe_unretained *)dlsym(RTLD_DEFAULT, "kCAContextCIFilterBehavior");
  NSDictionary *opts = filter && *filter ? @{*filter : @"ignore"} : @{};
  id<VFRemoteContext> ctx = [(Class<VFRemoteContext>)cls contextWithCGSConnection:conn() options:opts];
  if (!ctx || ![ctx respondsToSelector:@selector(contextId)] || ![ctx respondsToSelector:@selector(setLayer:)] || ![ctx contextId]) return;
  CALayer *root = [CALayer layer];
  root.frame = CGRectMake(0, 0, w, h);
  root.backgroundColor = NSColor.blackColor.CGColor;
  [ctx setLayer:root];
  remote_ctx = ctx;
  remote_root = root;
}

// The context id the app hosts, or 0 when the player shows its own window.
uint32_t vf_remote_context_id(void) { return remote_ctx ? [remote_ctx contextId] : 0; }

@interface VFView : NSView
@end
@implementation VFView
- (BOOL)acceptsFirstResponder {
  return YES;
}
- (void)keyDown:(NSEvent *)e {
  if (!on_event) return;
  NSString *c = e.charactersIgnoringModifiers;
  if ([c isEqualToString:@" "]) on_event(VF_EV_TOGGLE, 0);
  else if (e.keyCode == 123) on_event(VF_EV_SEEK_BY, -10);  // left arrow
  else if (e.keyCode == 124) on_event(VF_EV_SEEK_BY, 10);   // right arrow
  else if ([c isEqualToString:@"q"]) on_event(VF_EV_QUIT, 0);
  else [super keyDown:e];
}
@end

@interface VFDelegate : NSObject <NSWindowDelegate, NSApplicationDelegate>
@end
@implementation VFDelegate
- (void)windowWillClose:(NSNotification *)n {
  if (on_event) on_event(VF_EV_CLOSE, 0);
}
- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)a {
  return NO;  // closing the window stops playback; the controller decides when to quit
}
// Quit from the menu (or the Dock): the controller stops the video first, then quits (vf_app_quit).
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)a {
  if (quitting || !on_event || NSApp.activationPolicy != NSApplicationActivationPolicyRegular) return NSTerminateNow;
  on_event(VF_EV_QUIT, 0);
  return NSTerminateCancel;
}
- (void)applicationDidFinishLaunching:(NSNotification *)n {
  if (on_event) on_event(VF_EV_LAUNCHED, 0);
}
// A click on the Dock icon while the app runs (visible windows or not).
- (BOOL)applicationShouldHandleReopen:(NSApplication *)a hasVisibleWindows:(BOOL)visible {
  if (on_event) on_event(VF_EV_REOPEN, visible ? 1 : 0);
  return NO;  // the controller decides what to show
}
@end
static VFDelegate *delegate;

static void on_main(dispatch_block_t b) {
  if ([NSThread isMainThread]) b();
  else dispatch_async(dispatch_get_main_queue(), b);
}

// Whether the display is on. Neither CGDisplayIsAsleep nor NSWorkspace's screens-did-wake notification saw
// `pmset displaysleepnow` on the M1 Mac mini, but power management holds an assertion named "... display is on" exactly
// while it is (measured: present, gone during display sleep, back on waking). If that name ever changes this returns
// YES, and the only effect is that the window is not brought back to the front after a wake.
static BOOL display_is_on(void) {
  CFDictionaryRef byProcess = NULL;
  if (IOPMCopyAssertionsByProcess(&byProcess) != kIOReturnSuccess || !byProcess) return YES;
  __block BOOL seen_any = NO, on = NO;
  NSDictionary *d = (__bridge_transfer NSDictionary *)byProcess;
  [d enumerateKeysAndObjectsUsingBlock:^(id pid, NSArray *list, BOOL *stop) {
    for (NSDictionary *a in list) {
      NSString *name = a[(__bridge NSString *)kIOPMAssertionNameKey];
      if (![name isKindOfClass:NSString.class]) continue;
      seen_any = YES;
      if ([name hasSuffix:@"display is on"]) {
        on = YES;
        *stop = YES;
        return;
      }
    }
  }];
  return on || !seen_any;
}

static void poll_metrics(void) {  // main thread, every 2 s: the layer's own frame counters (none between videos)
  // Hosted by the app: the app says whether its window is on screen (vf_remote_set_view).
  if (!remote_root) atomic_store(&m_on_screen, win.visible && (win.occlusionState & NSWindowOcclusionStateVisible) ? 1 : 0);
  AVSampleBufferVideoRenderer *asked = renderer;
  if (!asked) return;
  [asked loadVideoPerformanceMetricsWithCompletionHandler:^(AVVideoPerformanceMetrics *pm) {
    if (!pm || asked != renderer) return;  // released or replaced while the answer was on its way
    atomic_store(&m_total, atomic_load(&m_base_total) + (long)pm.totalNumberOfFrames);
    atomic_store(&m_dropped, atomic_load(&m_base_dropped) + (long)pm.numberOfDroppedFrames);
    atomic_store(&m_optimized, atomic_load(&m_base_optimized) + (long)pm.numberOfFramesDisplayedUsingOptimizedCompositing);
    atomic_store(&m_metrics_at, (long long)clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
  }];
}

// ---- The app's video window: hosts the player's context (above). App process only.
static NSSize v_size;               // the window's starting size (settings)
static NSWindow *vwin;
static NSView *vview;
static NSTextField *vmessage;
static CALayer *vhost;
static uint32_t vhost_ctx;
static BOOL v_shown_once;
// What the app tells the player about the view, read from any thread (vf_video_view).
static _Atomic double v_width, v_height, v_scale;
static atomic_int v_on_screen;
static atomic_long v_number = -1;

static void activate_app(void) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
  [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
}

static void video_view_changed(void) {  // main thread
  if (!vwin) return;
  NSSize s = vview.bounds.size;
  atomic_store(&v_width, s.width);
  atomic_store(&v_height, s.height);
  atomic_store(&v_scale, vwin.backingScaleFactor);
  BOOL on = vwin.visible && (vwin.occlusionState & NSWindowOcclusionStateVisible);
  atomic_store(&v_on_screen, on ? 1 : 0);
  atomic_store(&v_number, vwin.visible ? (long)vwin.windowNumber : -1);
  if (on_event) on_event(VF_EV_VIDEO_VIEW, 0);
}

@interface VFVideoDelegate : NSObject <NSWindowDelegate>
@end
@implementation VFVideoDelegate
- (void)windowWillClose:(NSNotification *)n {
  if (on_event) on_event(VF_EV_VIDEO_CLOSE, 0);
}
- (void)windowDidResize:(NSNotification *)n {
  video_view_changed();
}
- (void)windowDidChangeOcclusionState:(NSNotification *)n {
  video_view_changed();
}
- (void)windowDidChangeBackingProperties:(NSNotification *)n {
  video_view_changed();
}
@end
static VFVideoDelegate *vdelegate;
static NSMenu *ctx_menu;  // the video's context menu (right-click or control-click)

static void make_video_window(void) {  // main thread
  vwin = [[NSWindow alloc] initWithContentRect:NSMakeRect(80, 200, v_size.width, v_size.height)
                                     styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable |
                                               NSWindowStyleMaskResizable
                                       backing:NSBackingStoreBuffered
                                         defer:YES];
  vwin.releasedWhenClosed = NO;
  vwin.backgroundColor = NSColor.blackColor;
  vdelegate = [VFVideoDelegate new];
  vwin.delegate = vdelegate;
  VFView *view = [[VFView alloc] initWithFrame:NSMakeRect(0, 0, v_size.width, v_size.height)];
  view.wantsLayer = YES;
  view.layer.backgroundColor = NSColor.blackColor.CGColor;
  view.menu = ctx_menu;
  vmessage = [NSTextField labelWithString:@""];
  vmessage.textColor = [NSColor colorWithWhite:0.85 alpha:1];
  vmessage.font = [NSFont systemFontOfSize:18 weight:NSFontWeightRegular];
  vmessage.alignment = NSTextAlignmentCenter;
  vmessage.translatesAutoresizingMaskIntoConstraints = NO;
  vmessage.hidden = YES;
  [view addSubview:vmessage];
  [NSLayoutConstraint activateConstraints:@[
    [vmessage.centerXAnchor constraintEqualToAnchor:view.centerXAnchor], [vmessage.centerYAnchor constraintEqualToAnchor:view.centerYAnchor],
    [vmessage.widthAnchor constraintLessThanOrEqualToAnchor:view.widthAnchor constant:-40]
  ]];
  vwin.contentView = view;
  vview = view;
  [vwin makeFirstResponder:view];
}

// Show the video window with the player's context `ctx` (0 keeps what it shows) and bring the app to the front.
void vf_video_show(uint32_t ctx, const char *title) {
  NSString *t = title && *title ? [NSString stringWithUTF8String:title] : nil;
  on_main(^{
    if (!vwin) make_video_window();
    if (ctx && ctx != vhost_ctx) {
      [vhost removeFromSuperlayer];
      vhost = nil;
      vhost_ctx = 0;
      Class hc = NSClassFromString(@"CALayerHost");
      if (hc) {
        CALayer *h = [hc new];
        [(id<VFLayerHost>)h setContextId:ctx];
        h.frame = vview.layer.bounds;
        h.autoresizingMask = kCALayerWidthSizable | kCALayerHeightSizable;
        [vview.layer insertSublayer:h atIndex:0];
        vhost = h;
        vhost_ctx = ctx;
      }
    }
    if (t) vwin.title = t;
    if (!vwin.visible && !v_shown_once) [vwin center];
    v_shown_once = YES;
    [vwin makeKeyAndOrderFront:nil];
    activate_app();
    video_view_changed();
  });
}

// Bring the video window forward (a Dock click while a video is loaded).
void vf_video_front(void) {
  on_main(^{
    if (!vwin || !vhost) return;
    [vwin makeKeyAndOrderFront:nil];
    activate_app();
  });
}

// Hide the video window and let go of the player's context (the player has stopped or is about to).
void vf_video_hide(void) {
  on_main(^{
    [vhost removeFromSuperlayer];
    vhost = nil;
    vhost_ctx = 0;
    vmessage.stringValue = @"";
    vmessage.hidden = YES;
    if (vwin.visible) [vwin orderOut:nil];
    video_view_changed();
    // Give back the pages the window's drawing left free while the video played (malloc keeps them otherwise).
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      malloc_zone_pressure_relief(NULL, 0);
    });
  });
}

// A short line of text over the video (NULL or "" hides it).
void vf_video_message(const char *text) {
  NSString *t = text && *text ? [NSString stringWithUTF8String:text] : nil;
  on_main(^{
    if (!vwin) make_video_window();
    vmessage.stringValue = t ?: @"";
    vmessage.hidden = (t == nil);
  });
}

// The video view as the player needs it: size in points, backing scale, and whether any of it is on screen.
void vf_video_view(double *w, double *h, double *scale, int *on_screen) {
  *w = atomic_load(&v_width);
  *h = atomic_load(&v_height);
  *scale = atomic_load(&v_scale);
  *on_screen = atomic_load(&v_on_screen);
}
long vf_video_window_number(void) { return atomic_load(&v_number); }

// Player: the app's view changed size, scale or visibility; the display layer follows it.
void vf_remote_set_view(double w, double h, double scale, int on_screen) {
  atomic_store(&m_on_screen, on_screen ? 1 : 0);
  on_main(^{
    if (!remote_root || w < 1 || h < 1) return;
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    remote_root.frame = CGRectMake(0, 0, w, h);
    remote_root.contentsScale = scale > 0 ? scale : 2;
    avlayer.frame = remote_root.bounds;
    avlayer.contentsScale = remote_root.contentsScale;
    [CATransaction commit];
  });
}

// ---- Menus (app process): the menu bar and the video's context menu share one builder and one state.
// Items carry their command as representedObject: "toggle", "seek:-10", "set:quality=720", "set:mute=toggle". The app
// pushes its state as JSON (vf_menu_state): the options, titles that depend on this Mac, and the Stats lines.
static NSDictionary *mstate;
static NSMenu *bar_playback;
static int menus_open;

@interface VFMenus : NSObject <NSMenuDelegate>
@end
static VFMenus *menus;

static NSMenuItem *mitem(NSString *title, NSString *cmd) {
  NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:title action:@selector(run:) keyEquivalent:@""];
  i.target = menus;
  i.representedObject = cmd;
  return i;
}

static NSMenu *msub(NSMenu *parent, NSString *title, NSString *tag) {
  NSMenu *m = [[NSMenu alloc] initWithTitle:title];
  m.delegate = menus;
  NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:title action:nil keyEquivalent:@""];
  i.representedObject = tag;
  i.submenu = m;
  [parent addItem:i];
  return m;
}

static void mchoices(NSMenu *m, NSString *key, NSArray<NSArray<NSString *> *> *choices) {
  for (NSArray<NSString *> *c in choices) [m addItem:mitem(c[1], [NSString stringWithFormat:@"set:%@=%@", key, c[0]])];
}

static NSMenu *build_playback(void) {
  NSMenu *m = [[NSMenu alloc] initWithTitle:@"Playback"];
  m.delegate = menus;
  NSMenuItem *pp = mitem(@"Play/Pause", @"toggle");
  pp.keyEquivalent = @" ";
  pp.keyEquivalentModifierMask = 0;
  [m addItem:pp];
  NSMenuItem *back = mitem(@"Back 10 Seconds", @"seek:-10");
  back.keyEquivalent = [NSString stringWithFormat:@"%C", (unichar)NSLeftArrowFunctionKey];
  back.keyEquivalentModifierMask = 0;
  [m addItem:back];
  NSMenuItem *fwd = mitem(@"Forward 10 Seconds", @"seek:10");
  fwd.keyEquivalent = [NSString stringWithFormat:@"%C", (unichar)NSRightArrowFunctionKey];
  fwd.keyEquivalentModifierMask = 0;
  [m addItem:fwd];
  [m addItem:NSMenuItem.separatorItem];
  mchoices(msub(m, @"Quality", @"menu:quality"), @"quality",
           @[ @[ @"auto", @"Auto" ], @[ @"2160", @"2160p (4K)" ], @[ @"1440", @"1440p" ], @[ @"1080", @"1080p" ], @[ @"720", @"720p" ],
              @[ @"480", @"480p" ], @[ @"360", @"360p" ] ]);
  mchoices(msub(m, @"Frame Rate", @"menu:fps"), @"fps", @[ @[ @"auto", @"Auto" ], @[ @"30", @"Up to 30 fps" ] ]);
  mchoices(msub(m, @"Codec", @"menu:codec"), @"codec", @[ @[ @"auto", @"Auto" ], @[ @"av1", @"AV1" ], @[ @"vp9", @"VP9" ], @[ @"h264", @"H.264" ] ]);
  [m addItem:mitem(@"Audio Only", @"set:audio_only=toggle")];
  [m addItem:NSMenuItem.separatorItem];
  [m addItem:mitem(@"Mute", @"set:mute=toggle")];
  mchoices(msub(m, @"Volume", @"menu:volume"), @"volume",
           @[ @[ @"1", @"100%" ], @[ @"0.75", @"75%" ], @[ @"0.5", @"50%" ], @[ @"0.25", @"25%" ], @[ @"0.1", @"10%" ] ]);
  mchoices(msub(m, @"Speed", @"menu:speed"), @"speed",
           @[ @[ @"0.5", @"0.5×" ], @[ @"0.75", @"0.75×" ], @[ @"1", @"Normal" ], @[ @"1.25", @"1.25×" ], @[ @"1.5", @"1.5×" ], @[ @"2", @"2×" ] ]);
  [m addItem:NSMenuItem.separatorItem];
  mchoices(msub(m, @"Buffer", @"menu:buffer"), @"buffer",
           @[ @[ @"small", @"Small (least memory)" ], @[ @"normal", @"Normal" ], @[ @"large", @"Large (for slow networks)" ] ]);
  [m addItem:mitem(@"Hardware Decoding", @"set:hw_decode=toggle")];
  [m addItem:NSMenuItem.separatorItem];
  [m addItem:mitem(@"Output: System default", @"info:output")];
  msub(m, @"Stats", @"stats");
  return m;
}

static void fill_stats(NSMenu *m) {
  [m removeAllItems];
  NSArray *lines = [mstate[@"stats"] isKindOfClass:NSArray.class] ? mstate[@"stats"] : @[ @"Nothing is playing" ];
  NSFont *font = [NSFont monospacedDigitSystemFontOfSize:NSFont.systemFontSize weight:NSFontWeightRegular];
  for (id line in lines) {
    NSMenuItem *i = mitem([line description], @"info:stat");
    i.attributedTitle = [[NSAttributedString alloc] initWithString:[line description] attributes:@{NSFontAttributeName : font}];
    [m addItem:i];
  }
}

static void apply_state(NSMenu *m) {  // main thread
  NSDictionary *opts = [mstate[@"options"] isKindOfClass:NSDictionary.class] ? mstate[@"options"] : @{};
  NSDictionary *titles = [mstate[@"titles"] isKindOfClass:NSDictionary.class] ? mstate[@"titles"] : @{};
  for (NSMenuItem *i in m.itemArray) {
    NSString *cmd = [i.representedObject isKindOfClass:NSString.class] ? i.representedObject : nil;
    if (!cmd) continue;
    if (i.submenu) {
      if ([cmd isEqualToString:@"stats"]) fill_stats(i.submenu);
      else apply_state(i.submenu);
    }
    NSString *title = titles[cmd];
    if ([title isKindOfClass:NSString.class] && ![i.title isEqualToString:title]) i.title = title;
    if (![cmd hasPrefix:@"set:"]) continue;
    NSRange eq = [cmd rangeOfString:@"="];
    if (eq.location == NSNotFound) continue;
    NSString *key = [cmd substringWithRange:NSMakeRange(4, eq.location - 4)], *val = [cmd substringFromIndex:eq.location + 1];
    id cur = opts[key];
    BOOL on;
    if ([val isEqualToString:@"toggle"]) on = [cur respondsToSelector:@selector(boolValue)] && [cur boolValue];
    else if ([cur isKindOfClass:NSNumber.class]) on = fabs([cur doubleValue] - val.doubleValue) < 1e-6;
    else on = [[cur description] isEqualToString:val];
    i.state = on ? NSControlStateValueOn : NSControlStateValueOff;
  }
}

@implementation VFMenus
- (void)run:(NSMenuItem *)i {
  if (on_command && [i.representedObject isKindOfClass:NSString.class]) on_command([i.representedObject UTF8String]);
}
- (BOOL)validateMenuItem:(NSMenuItem *)i {
  NSString *c = [i.representedObject isKindOfClass:NSString.class] ? i.representedObject : @"";
  if ([c hasPrefix:@"info:"]) return NO;
  if ([c isEqualToString:@"toggle"] || [c hasPrefix:@"seek:"]) {
    // Space and the arrows are plain keys: as shortcuts they act only while the video window has the keyboard, so they
    // still type into the search field.
    if (NSApp.currentEvent.type == NSEventTypeKeyDown && !vwin.isKeyWindow) return NO;
    return [mstate[@"loaded"] boolValue];
  }
  return YES;
}
- (void)menuNeedsUpdate:(NSMenu *)m {
  apply_state(m);
}
- (void)menuWillOpen:(NSMenu *)m {
  if (menus_open++ == 0 && on_command) on_command("menu:open");  // the app refreshes Stats while a menu is open
}
- (void)menuDidClose:(NSMenu *)m {
  if (menus_open > 0 && --menus_open == 0 && on_command) on_command("menu:close");
}
@end

// The app's state for the menus, as JSON: {"loaded": bool, "options": {...}, "titles": {cmd: title}, "stats": [lines]}.
void vf_menu_state(const char *json) {
  NSData *d = json ? [NSData dataWithBytes:json length:strlen(json)] : nil;
  NSDictionary *st = d ? [NSJSONSerialization JSONObjectWithData:d options:0 error:nil] : nil;
  if (![st isKindOfClass:NSDictionary.class]) return;
  on_main(^{
    mstate = st;
    if (bar_playback) apply_state(bar_playback);
    if (ctx_menu) apply_state(ctx_menu);
  });
}

static void add_menu(NSMenu *bar, NSMenu *m) {
  NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:m.title action:nil keyEquivalent:@""];
  i.submenu = m;
  [bar addItem:i];
}

// The app's menu bar: the app menu (About, the library items once the window has them, Hide, Quit), Edit (for the
// search field), Playback, and Window.
static void build_main_menu(NSString *name) {
  menus = [VFMenus new];
  NSMenu *bar = [NSMenu new];
  NSMenu *app = [[NSMenu alloc] initWithTitle:name];
  [app addItemWithTitle:[@"About " stringByAppendingString:name] action:@selector(orderFrontStandardAboutPanel:) keyEquivalent:@""];
  [app addItem:NSMenuItem.separatorItem];
  [app addItemWithTitle:[@"Hide " stringByAppendingString:name] action:@selector(hide:) keyEquivalent:@"h"];
  NSMenuItem *others = [app addItemWithTitle:@"Hide Others" action:@selector(hideOtherApplications:) keyEquivalent:@"h"];
  others.keyEquivalentModifierMask = NSEventModifierFlagOption | NSEventModifierFlagCommand;
  [app addItemWithTitle:@"Show All" action:@selector(unhideAllApplications:) keyEquivalent:@""];
  [app addItem:NSMenuItem.separatorItem];
  [app addItemWithTitle:[@"Quit " stringByAppendingString:name] action:@selector(terminate:) keyEquivalent:@"q"];
  add_menu(bar, app);

  NSMenu *edit = [[NSMenu alloc] initWithTitle:@"Edit"];
  [edit addItemWithTitle:@"Undo" action:@selector(undo:) keyEquivalent:@"z"];
  [edit addItemWithTitle:@"Redo" action:@selector(redo:) keyEquivalent:@"Z"];
  [edit addItem:NSMenuItem.separatorItem];
  [edit addItemWithTitle:@"Cut" action:@selector(cut:) keyEquivalent:@"x"];
  [edit addItemWithTitle:@"Copy" action:@selector(copy:) keyEquivalent:@"c"];
  [edit addItemWithTitle:@"Paste" action:@selector(paste:) keyEquivalent:@"v"];
  [edit addItemWithTitle:@"Select All" action:@selector(selectAll:) keyEquivalent:@"a"];
  add_menu(bar, edit);

  bar_playback = build_playback();
  add_menu(bar, bar_playback);
  ctx_menu = build_playback();

  NSMenu *window = [[NSMenu alloc] initWithTitle:@"Window"];
  [window addItemWithTitle:@"Minimize" action:@selector(performMiniaturize:) keyEquivalent:@"m"];
  [window addItemWithTitle:@"Zoom" action:@selector(performZoom:) keyEquivalent:@""];
  [window addItemWithTitle:@"Close" action:@selector(performClose:) keyEquivalent:@"w"];
  [window addItem:NSMenuItem.separatorItem];
  [window addItemWithTitle:@"Bring All to Front" action:@selector(arrangeInFront:) keyEquivalent:@""];
  add_menu(bar, window);
  NSApp.windowsMenu = window;
  NSApp.mainMenu = bar;
}

// ---- Sound output (player process): the system's default output device, its name, and a watch for changes.
static AudioObjectPropertyAddress default_output_addr = {kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal,
                                                         kAudioObjectPropertyElementMain};

uint32_t vf_default_output_device(void) {
  AudioDeviceID d = kAudioObjectUnknown;
  UInt32 size = sizeof d;
  if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &default_output_addr, 0, NULL, &size, &d) != noErr) return 0;
  return d;
}

// The device's name (as Sound settings shows it), or NULL. The caller frees it with vf_free.
char *vf_audio_device_name(uint32_t dev) {
  AudioObjectPropertyAddress a = {kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
  CFStringRef name = NULL;
  UInt32 size = sizeof name;
  if (!dev || AudioObjectGetPropertyData(dev, &a, 0, NULL, &size, &name) != noErr || !name) return NULL;
  NSString *s = (__bridge_transfer NSString *)name;
  return strdup(s.UTF8String ?: "");
}

typedef void (*vf_output_fn)(uint32_t dev);
// Call `f` with the new device whenever the system's default output changes (on a background queue).
void vf_watch_default_output(vf_output_fn f) {
  AudioObjectAddPropertyListenerBlock(kAudioObjectSystemObject, &default_output_addr, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0),
                                      ^(UInt32 n, const AudioObjectPropertyAddress *addrs) {
                                        f(vf_default_output_device());
                                      });
}

// accessory: the player process: no Dock icon or menu bar; it renders into a context the app hosts (or, as a fallback,
// into a window of its own).
void vf_app_init(const char *app_name, int w, int h, vf_event_fn handler, int accessory) {
  on_event = handler;
  [NSApplication sharedApplication];
  [NSApp setActivationPolicy:accessory ? NSApplicationActivationPolicyAccessory : NSApplicationActivationPolicyRegular];
  delegate = [VFDelegate new];
  NSApp.delegate = delegate;
  NSString *name = [NSString stringWithUTF8String:app_name];
  v_size = NSMakeSize(w, h);
  if (accessory) remote_init(w, h);
  else build_main_menu(name);

  // The window: the app's own (search and the list), or the player's fallback. A hosted player has none (it costs
  // memory: AppKit's window, layout and title bar machinery).
  if (!remote_root) {
    win = [[NSWindow alloc] initWithContentRect:NSMakeRect(80, 200, w, h)
                                      styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable |
                                                NSWindowStyleMaskResizable
                                        backing:NSBackingStoreBuffered
                                          defer:YES];
    win.releasedWhenClosed = NO;
    win.title = name;
    win.delegate = delegate;
    win.backgroundColor = NSColor.blackColor;
    VFView *view = [[VFView alloc] initWithFrame:NSMakeRect(0, 0, w, h)];
    view.wantsLayer = YES;
    view.layer.backgroundColor = NSColor.blackColor.CGColor;
    // The display layer is created for each video and released on stop (vf_presenter_prepare / vf_presenter_release).
    message = [NSTextField labelWithString:@""];
    message.textColor = [NSColor colorWithWhite:0.85 alpha:1];
    message.font = [NSFont systemFontOfSize:18 weight:NSFontWeightRegular];
    message.alignment = NSTextAlignmentCenter;
    message.translatesAutoresizingMaskIntoConstraints = NO;
    message.hidden = YES;
    [view addSubview:message];
    [NSLayoutConstraint activateConstraints:@[
      [message.centerXAnchor constraintEqualToAnchor:view.centerXAnchor], [message.centerYAnchor constraintEqualToAnchor:view.centerYAnchor],
      [message.widthAnchor constraintLessThanOrEqualToAnchor:view.widthAnchor constant:-40]
    ]];
    win.contentView = view;
    content = view;
    [win makeFirstResponder:view];
  }

  // The player's window after the display wakes: in the display-sleep test it came back behind the window of the app
  // that was active before (the player, an accessory process, is not the app macOS reactivates), so the video went on
  // playing unseen. On waking, a visible player window is brought back to the front.
  __block BOOL display_on = YES;
  NSTimer *t = [NSTimer timerWithTimeInterval:2.0 repeats:YES block:^(NSTimer *timer) {
    poll_metrics();  // the freeze watchdog (engine.rs) reads these too
    if (!accessory || remote_root) return;  // only the player's own window (the fallback) needs this
    BOOL on = display_is_on();
    if (on && !display_on && win.visible) {
      [win orderFrontRegardless];
      [NSApp activateIgnoringOtherApps:YES];
    }
    display_on = on;
  }];
  [[NSRunLoop mainRunLoop] addTimer:t forMode:NSRunLoopCommonModes];
}

void vf_app_run(void) { [NSApp run]; }

void vf_app_quit(void) {
  on_main(^{
    quitting = YES;
    [NSApp terminate:nil];
  });
}

void vf_window_show(const char *title) {
  NSString *t = title && *title ? [NSString stringWithUTF8String:title] : nil;
  on_main(^{
    if (t) win.title = t;
    if (avlayer) avlayer.contentsScale = win.backingScaleFactor;
    if (!win.visible && !shown_once) [win center];
    shown_once = YES;
    [win makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
  });
}

void vf_window_hide(void) {
  on_main(^{
    [win orderOut:nil];
  });
}

// Let another process of this app (the player) come to the front: macOS 14 and later activate cooperatively.
void vf_yield_activation(int pid) {
  on_main(^{
    NSRunningApplication *a = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (!a) return;
    if (@available(macOS 14, *)) [NSApp yieldActivationToApplication:a];
  });
}

void vf_window_set_size(int w, int h) {
  on_main(^{
    [win setContentSize:NSMakeSize(w, h)];
  });
}

// Show a short line of text over the empty picture (NULL or "" hides it).
void vf_window_message(const char *text) {
  NSString *t = text && *text ? [NSString stringWithUTF8String:text] : nil;
  on_main(^{
    message.stringValue = t ?: @"";
    message.hidden = (t == nil);
  });
}

// The clipboard's plain text, or NULL. The caller frees it with vf_free. Read only when the user clicks the app.
char *vf_clipboard_text(void) {
  __block char *out = NULL;
  void (^read)(void) = ^{
    NSString *s = [NSPasteboard.generalPasteboard stringForType:NSPasteboardTypeString];
    if (s) out = strdup(s.UTF8String);
  };
  if ([NSThread isMainThread]) read();
  else dispatch_sync(dispatch_get_main_queue(), read);
  return out;
}

void vf_free(char *p) { free(p); }

int vf_window_visible(void) { return win.visible ? 1 : 0; }

// 1 when some part of the window is visible on screen (not covered, not minimised, screen not asleep or locked).
int vf_window_on_screen(void) { return win.visible && (win.occlusionState & NSWindowOcclusionStateVisible) ? 1 : 0; }

long vf_window_number(void) { return win.visible ? (long)win.windowNumber : -1; }

// Hardware decoding available on this Mac for a CoreMedia codec type ('vp09', 'av01', 'avc1').
int vf_hw_decode_supported(uint32_t codec) {
  if (codec == kCMVideoCodecType_VP9) VTRegisterSupplementalVideoDecoderIfAvailable(codec);
  return VTIsHardwareDecodeSupported(codec) ? 1 : 0;
}

static void on_main_sync(dispatch_block_t b) {
  if ([NSThread isMainThread]) b();
  else dispatch_sync(dispatch_get_main_queue(), b);
}

// Create the display layer, its clock and its renderer for a new video (the previous one must be released first).
// Runs on the main thread and returns once the layer is in the window, so frames can be enqueued from any thread.
static void make_layer(void) {  // main thread
  if (avlayer) return;
  CALayer *root = remote_root ?: content.layer;
  avlayer = [AVSampleBufferDisplayLayer layer];
  avlayer.frame = root.bounds;
  avlayer.autoresizingMask = kCALayerWidthSizable | kCALayerHeightSizable;
  avlayer.videoGravity = AVLayerVideoGravityResizeAspect;
  avlayer.contentsScale = remote_root ? remote_root.contentsScale : win.backingScaleFactor;
  CMTimebaseCreateWithSourceClock(NULL, CMClockGetHostTimeClock(), &timebase);
  CMTimebaseSetRate(timebase, 0.0);
  avlayer.controlTimebase = timebase;
  renderer = avlayer.sampleBufferRenderer;
  [root insertSublayer:avlayer atIndex:0];
}

static void drop_layer(void) {  // main thread
  if (renderer) [renderer flushWithRemovalOfDisplayedImage:YES completionHandler:nil];
  [avlayer removeFromSuperlayer];
  avlayer.controlTimebase = nil;
  avlayer = nil;
  renderer = nil;
  if (timebase) CFRelease(timebase);
  timebase = NULL;
  if (fmt) CFRelease(fmt);
  fmt = NULL;
}

void vf_presenter_prepare(void) {
  on_main_sync(^{
    make_layer();
  });
}

// Release what a video held in the presenter: the queued and displayed frames, the layer, its renderer and clock, and
// the format description. Call only after the threads that enqueue frames have stopped.
void vf_presenter_release(void) {
  on_main_sync(^{
    @autoreleasepool {
      atomic_fetch_add(&p_released, 1);
      drop_layer();
      atomic_store(&m_base_total, 0);
      atomic_store(&m_base_dropped, 0);
      atomic_store(&m_base_optimized, 0);
      atomic_store(&m_total, -1);
      atomic_store(&m_dropped, -1);
      atomic_store(&m_optimized, -1);
      atomic_store(&m_metrics_at, 0);
      [CATransaction flush];
    }
  });
}

// Replace a wedged layer with a new one (its clock stopped at 0; the caller sets it again), on the main thread without
// waiting for it: the caller (the thread that enqueues frames) watches vf_presenter_replaced. Not waiting matters: the
// main thread may be stopping the video and waiting for that thread to end. A release in between drops the request.
// The frame counters go on from the old layer's last reading.
int vf_presenter_replaced(void) { return atomic_load(&p_replaced); }

void vf_presenter_replace(void) {
  int gen = atomic_load(&p_released);
  dispatch_async(dispatch_get_main_queue(), ^{
    @autoreleasepool {
      if (gen != atomic_load(&p_released) || !avlayer) {
        atomic_fetch_add(&p_replaced, 1);
        return;
      }
      atomic_store(&m_base_total, MAX(0, atomic_load(&m_total)));
      atomic_store(&m_base_dropped, MAX(0, atomic_load(&m_dropped)));
      atomic_store(&m_base_optimized, MAX(0, atomic_load(&m_optimized)));
      drop_layer();
      make_layer();
      [CATransaction flush];
      atomic_fetch_add(&p_replaced, 1);
    }
  });
}

int vf_presenter_ready(void) { return renderer.readyForMoreMediaData ? 1 : 0; }

// Status of the renderer: 0 unknown, 1 rendering, 2 failed.
int vf_presenter_status(void) { return (int)renderer.status; }

// Whether the renderer waits for a flush before it decodes again (macOS 14 and later; set when decoder use is not permitted).
int vf_presenter_requires_flush(void) {
  if (@available(macOS 14, *)) return renderer.requiresFlushToResumeDecoding ? 1 : 0;
  return 0;
}

// The renderer's error when it failed, or NULL. The caller frees it with vf_free.
char *vf_presenter_error(void) {
  NSError *e = renderer.error;
  return e ? strdup(e.description.UTF8String ?: "") : NULL;
}

// Enqueue one frame. The caller keeps its own reference to pb.
int vf_presenter_enqueue(CVPixelBufferRef pb, int64_t pts_ns) {
  if (!fmt || !CMVideoFormatDescriptionMatchesImageBuffer(fmt, pb)) {
    if (fmt) CFRelease(fmt);
    fmt = NULL;
    if (CMVideoFormatDescriptionCreateForImageBuffer(NULL, pb, &fmt) != noErr) return -1;
  }
  CMSampleTimingInfo timing = {.duration = kCMTimeInvalid, .presentationTimeStamp = CMTimeMake(pts_ns, 1000000000), .decodeTimeStamp = kCMTimeInvalid};
  CMSampleBufferRef sb = NULL;
  if (CMSampleBufferCreateReadyWithImageBuffer(NULL, pb, fmt, &timing, &sb) != noErr || !sb) return -2;
  @autoreleasepool {  // frames arrive on a thread with no run loop, so drain what the renderer autoreleases now
    [renderer enqueueSampleBuffer:sb];
  }
  CFRelease(sb);
  return 0;
}

void vf_presenter_set_time(int64_t ns, double rate) {
  if (timebase) CMTimebaseSetRateAndAnchorTime(timebase, rate, CMTimeMake(ns, 1000000000), CMClockGetTime(CMClockGetHostTimeClock()));
}

void vf_presenter_set_rate(double rate) {
  if (timebase) CMTimebaseSetRate(timebase, rate);
}

int64_t vf_presenter_time_ns(void) {
  if (!timebase) return 0;
  CMTime t = CMTimeConvertScale(CMTimebaseGetTime(timebase), 1000000000, kCMTimeRoundingMethod_Default);
  return t.value;
}

// Drop queued frames (after a seek); the frame on screen stays until the next one arrives.
void vf_presenter_flush(void) { [renderer flush]; }

void vf_presenter_metrics(long *total, long *dropped, long *optimized) {
  *total = atomic_load(&m_total);
  *dropped = atomic_load(&m_dropped);
  *optimized = atomic_load(&m_optimized);
}

// For the freeze watchdog, from any thread: whether the window was on screen at the last poll, and how old the layer's
// counters are in milliseconds (-1 before the first answer).
void vf_presenter_watch(int *on_screen, int64_t *metrics_age_ms) {
  *on_screen = atomic_load(&m_on_screen);
  long long at = atomic_load(&m_metrics_at);
  *metrics_age_ms = at ? ((long long)clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - at) / 1000000 : -1;
}

// Fallback when the decoder's own pixel buffer is missing: copy NV12 planes into a new IOSurface-backed buffer.
CVPixelBufferRef vf_pixelbuffer_from_nv12(int w, int h, const uint8_t *y, size_t ys, const uint8_t *uv, size_t uvs) {
  NSDictionary *attrs = @{(id)kCVPixelBufferIOSurfacePropertiesKey : @{}};
  CVPixelBufferRef pb = NULL;
  if (CVPixelBufferCreate(NULL, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, (__bridge CFDictionaryRef)attrs, &pb) != kCVReturnSuccess) return NULL;
  CVPixelBufferLockBaseAddress(pb, 0);
  const uint8_t *src[2] = {y, uv};
  size_t ss[2] = {ys, uvs};
  for (int p = 0; p < 2; p++) {
    uint8_t *dst = CVPixelBufferGetBaseAddressOfPlane(pb, p);
    size_t ds = CVPixelBufferGetBytesPerRowOfPlane(pb, p), rows = CVPixelBufferGetHeightOfPlane(pb, p), row = MIN(ss[p], ds);
    for (size_t r = 0; r < rows; r++) memcpy(dst + r * ds, src[p] + r * ss[p], row);
  }
  CVPixelBufferUnlockBaseAddress(pb, 0);
  return pb;
}

int vf_pixelbuffer_has_iosurface(CVPixelBufferRef pb) { return CVPixelBufferGetIOSurface(pb) ? 1 : 0; }

// ---- The app's own window: a search field and a list of videos (search results). The player process never builds it.

static NSSearchField *search;
static NSTableView *table;
static NSArray<NSString *> *rows;
// The video id of each row: a pick names the video, never a row number (the app's list may have changed meanwhile).
static NSArray<NSString *> *rowIds;
// The dim row under the list ("Loading more…", "End of results"), or nil; whether another page can be asked for, and
// whether one is on its way.
static NSString *footer;
static BOOL canMore, loadingMore;
static void vf_check_near_end(int rows_ahead);

// Play the video of row r: the app gets "pick:<video id>" on its command handler.
static void vf_pick_row(NSInteger r) {
  if (r < 0 || r >= (NSInteger)rowIds.count || !on_command) return;
  on_command([[@"pick:" stringByAppendingString:rowIds[(NSUInteger)r]] UTF8String]);
}

@interface VFTable : NSTableView
@end
@implementation VFTable
- (void)keyDown:(NSEvent *)e {
  if ((e.keyCode == 36 || e.keyCode == 76) && self.selectedRow >= 0) vf_pick_row(self.selectedRow);  // Return
  else [super keyDown:e];
}
@end

@interface VFList : NSObject <NSTableViewDataSource, NSTableViewDelegate>
@end
@implementation VFList
- (NSInteger)numberOfRowsInTableView:(NSTableView *)t {
  return (NSInteger)rows.count + (footer ? 1 : 0);
}
- (BOOL)tableView:(NSTableView *)t shouldSelectRow:(NSInteger)r {
  return r < (NSInteger)rows.count;  // not the footer
}
- (void)scrolled:(NSNotification *)n {
  vf_check_near_end(5);
}
- (NSView *)tableView:(NSTableView *)t viewForTableColumn:(NSTableColumn *)c row:(NSInteger)r {
  NSTextField *f = [t makeViewWithIdentifier:@"row" owner:self];
  if (!f) {
    f = [NSTextField labelWithString:@""];
    f.identifier = @"row";
    f.lineBreakMode = NSLineBreakByTruncatingTail;
  }
  BOOL isRow = r < (NSInteger)rows.count;
  f.textColor = [NSColor colorWithWhite:isRow ? 0.9 : 0.55 alpha:1];  // views are reused: set it every time
  f.stringValue = isRow ? rows[(NSUInteger)r] : (footer ?: @"");
  return f;
}
- (void)searchEntered:(NSSearchField *)s {
  if (on_event && s.stringValue.length) on_event(VF_EV_SEARCH, 0);
}
- (void)rowPicked:(id)sender {
  vf_pick_row(table.clickedRow);
}
- (void)showHistory:(id)sender {
  if (on_event) on_event(VF_EV_HISTORY, 0);
}
- (void)showWatchLater:(id)sender {
  if (on_event) on_event(VF_EV_WATCH_LATER, 0);
}
- (void)showFeed:(id)sender {
  if (on_event) on_event(VF_EV_FEED, 0);
}
- (void)showSearch:(id)sender {
  [win makeKeyAndOrderFront:nil];
  [NSApp activateIgnoringOtherApps:YES];
  [win makeFirstResponder:search];
}
@end
static VFList *list;

// Add the search field and the list to the window (the app process only, once, before the window is shown).
void vf_library_enable(void) {
  on_main_sync(^{
    if (search) return;
    list = [VFList new];
    win.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    search = [NSSearchField new];
    search.placeholderString = @"Search YouTube";
    search.sendsWholeSearchString = YES;
    search.target = list;
    search.action = @selector(searchEntered:);
    search.translatesAutoresizingMaskIntoConstraints = NO;
    table = [VFTable new];
    NSTableColumn *col = [[NSTableColumn alloc] initWithIdentifier:@"video"];
    col.resizingMask = NSTableColumnAutoresizingMask;
    [table addTableColumn:col];
    table.headerView = nil;
    table.columnAutoresizingStyle = NSTableViewUniformColumnAutoresizingStyle;
    table.backgroundColor = NSColor.clearColor;
    table.rowHeight = 24;
    table.dataSource = list;
    table.delegate = list;
    table.target = list;
    table.doubleAction = @selector(rowPicked:);
    NSScrollView *scroll = [NSScrollView new];
    scroll.documentView = table;
    scroll.hasVerticalScroller = YES;
    scroll.drawsBackground = NO;
    scroll.translatesAutoresizingMaskIntoConstraints = NO;
    scroll.contentView.postsBoundsChangedNotifications = YES;
    [NSNotificationCenter.defaultCenter addObserver:list selector:@selector(scrolled:) name:NSViewBoundsDidChangeNotification object:scroll.contentView];
    [content addSubview:search];
    [content addSubview:scroll positioned:NSWindowBelow relativeTo:message];
    [NSLayoutConstraint activateConstraints:@[
      [search.topAnchor constraintEqualToAnchor:content.topAnchor constant:12],
      [search.leadingAnchor constraintEqualToAnchor:content.leadingAnchor constant:12],
      [search.trailingAnchor constraintEqualToAnchor:content.trailingAnchor constant:-12],
      [scroll.topAnchor constraintEqualToAnchor:search.bottomAnchor constant:8],
      [scroll.leadingAnchor constraintEqualToAnchor:content.leadingAnchor],
      [scroll.trailingAnchor constraintEqualToAnchor:content.trailingAnchor],
      [scroll.bottomAnchor constraintEqualToAnchor:content.bottomAnchor],
    ]];
    NSMenu *appMenu = NSApp.mainMenu.itemArray.firstObject.submenu;
    NSMenuItem *find = [[NSMenuItem alloc] initWithTitle:@"Search…" action:@selector(showSearch:) keyEquivalent:@"f"];
    find.target = list;
    [appMenu insertItem:find atIndex:2];  // after About and its separator
    NSMenuItem *fresh = [[NSMenuItem alloc] initWithTitle:@"New Videos" action:@selector(showFeed:) keyEquivalent:@"n"];
    fresh.target = list;
    [appMenu insertItem:fresh atIndex:3];
    NSMenuItem *hist = [[NSMenuItem alloc] initWithTitle:@"History (signed in)" action:@selector(showHistory:) keyEquivalent:@"y"];
    hist.target = list;
    [appMenu insertItem:hist atIndex:4];
    NSMenuItem *later = [[NSMenuItem alloc] initWithTitle:@"Watch Later (signed in)" action:@selector(showWatchLater:) keyEquivalent:@"l"];
    later.target = list;
    [appMenu insertItem:later atIndex:5];
    [appMenu insertItem:mitem(@"Clear Table Cache", @"cache:clear") atIndex:6];  // the fetched details (cache.rs)
    [appMenu insertItem:[NSMenuItem separatorItem] atIndex:7];
  });
}

// The text in the search field, or NULL. The caller frees it with vf_free.
char *vf_library_query(void) {
  __block char *out = NULL;
  on_main_sync(^{
    if (search.stringValue.length) out = strdup(search.stringValue.UTF8String);
  });
  return out;
}

static NSArray<NSString *> *vf_strings(const char *const *s, int n) {
  NSMutableArray<NSString *> *a = [NSMutableArray arrayWithCapacity:(NSUInteger)MAX(n, 0)];
  for (int i = 0; i < n; i++) [a addObject:[NSString stringWithUTF8String:s[i]] ?: @""];
  return a;
}

// Show these lines as the list (n = 0 empties it), each with its video id; query, when given, goes into the search
// field.
void vf_library_set(const char *query, const char *const *lines, const char *const *ids, int n) {
  NSArray<NSString *> *a = vf_strings(lines, n), *d = vf_strings(ids, n);
  NSString *q = query ? [NSString stringWithUTF8String:query] : nil;
  on_main(^{
    rows = a;
    rowIds = d;
    footer = nil;
    canMore = loadingMore = NO;
    if (q) search.stringValue = q;
    [table reloadData];
    [table scrollRowToVisible:0];  // a new list starts at its top
    if (n > 0) message.hidden = YES;
  });
}

// When the end of the list is within `rows_ahead` rows of the view and another page can be loaded: show "Loading more…"
// and ask once. The app answers with vf_library_append and vf_library_footer. Scrolling asks five rows ahead; a list
// that arrives is checked with 0, so a page is loaded without scrolling only when the window shows the whole list.
static void vf_check_near_end(int rows_ahead) {
  if (!canMore || loadingMore || !rows.count || !table) return;
  NSRect seen = table.visibleRect;
  if (NSHeight(table.bounds) - NSMaxY(seen) > rows_ahead * (table.rowHeight + table.intercellSpacing.height) + 1) return;
  loadingMore = YES;
  BOOL had = footer != nil;
  footer = @"Loading more…";
  if (had) [table reloadDataForRowIndexes:[NSIndexSet indexSetWithIndex:rows.count] columnIndexes:[NSIndexSet indexSetWithIndex:0]];
  else [table insertRowsAtIndexes:[NSIndexSet indexSetWithIndex:rows.count] withAnimation:NSTableViewAnimationEffectNone];
  if (on_event) on_event(VF_EV_MORE, (double)rows.count);
}

// Add lines (and their video ids) at the end of the list, where the footer was; the scroll position stays.
void vf_library_append(const char *const *lines, const char *const *ids, int n) {
  NSArray<NSString *> *a = vf_strings(lines, n), *d = vf_strings(ids, n);
  on_main(^{
    NSUInteger at = rows.count;
    rows = [rows ?: @[] arrayByAddingObjectsFromArray:a];
    rowIds = [rowIds ?: @[] arrayByAddingObjectsFromArray:d];
    if (a.count) [table insertRowsAtIndexes:[NSIndexSet indexSetWithIndexesInRange:NSMakeRange(at, a.count)] withAnimation:NSTableViewAnimationEffectNone];
  });
}

// The row under the list (text NULL: none), and whether scrolling near the end asks for another page.
void vf_library_footer(const char *text, int more) {
  NSString *t = text ? [NSString stringWithUTF8String:text] : nil;
  on_main(^{
    footer = t;
    canMore = more != 0;
    loadingMore = NO;
    [table reloadData];
    dispatch_async(dispatch_get_main_queue(), ^{ vf_check_near_end(0); });  // a tall window may already show the end
  });
}
