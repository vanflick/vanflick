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
#import "presenter.h"

typedef void (*vf_event_fn)(int event, double value);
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

// Whether the system offers both sides. Without them the player shows a window of its own and the app shows none.
static BOOL can_host(void) {
  Class cls = NSClassFromString(@"CAContext");
  return cls && dlsym(RTLD_DEFAULT, "CGSMainConnectionID") && NSClassFromString(@"CALayerHost") &&
         [cls respondsToSelector:@selector(contextWithCGSConnection:options:)];
}

// Player, main thread: make the context. Leaves remote_root nil when the system does not offer it.
static void remote_init(int w, int h) {
  if (!can_host()) return;
  Class cls = NSClassFromString(@"CAContext");
  uint32_t (*conn)(void) = (uint32_t (*)(void))dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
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

// The results window's content. It holds the keyboard until something in it is clicked (the search field would take it
// otherwise, with a text editor of 2 MB), and has no keys: one the table does not use never plays, seeks or quits.
@interface VFContent : NSView
@end
@implementation VFContent
- (BOOL)acceptsFirstResponder {
  return YES;
}
@end

// The picture's view: the app's video window, and the player's own window when nothing hosts it.
@interface VFView : NSView
@end
@implementation VFView
- (BOOL)acceptsFirstResponder {
  return YES;
}
- (void)keyDown:(NSEvent *)e {
  if (!on_event) return;
  NSString *c = e.charactersIgnoringModifiers;
  // [ and ], also where they are typed with Option (German, French, ...). On a keyboard that has other letters on the two
  // keys right of P, those keys jump too, whatever is printed on them.
  NSEventModifierFlags f = e.modifierFlags & (NSEventModifierFlagCommand | NSEventModifierFlagControl | NSEventModifierFlagOption);
  BOOL plain = !(f & ~NSEventModifierFlagOption);
  BOOL back = plain && ([e.characters isEqualToString:@"["] || (!f && e.keyCode == 33 && ![c isEqualToString:@"]"]));
  BOOL forward = plain && ([e.characters isEqualToString:@"]"] || (!f && e.keyCode == 30 && ![c isEqualToString:@"["]));
  if ((back || forward) && on_command) {
    on_command([NSString stringWithFormat:@"jump:%@%@", back ? @"back" : @"forward", e.isARepeat ? @":held" : @""].UTF8String);
    return;
  }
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

// ---- The app's video window: hosts the player's context (above). App process only. It exists while a video is loaded:
// it is made when one starts and let go when that ends, so its surfaces are not kept between videos.
static NSSize v_size;               // the video's usual size (settings)
static NSPanel *vwin;
static NSView *vview;
static NSTextField *vmessage;
static CALayer *vhost;
static uint32_t vhost_ctx;
static const vf_placer *placer;     // place.rs: where the window goes, and what is remembered
static double v_aspect;             // the shape the window has now (width over height), 0 before the first
static double v_next_aspect;        // full screen: the shape to take on leaving it
static NSRect v_placed;             // the frame given last: another one now means the person moved or resized it
static BOOL v_full, v_closing;      // in full screen or on the way in or out; to be closed once out of it
// What the app tells the player about the view, read from any thread (vf_video_view).
static _Atomic double v_width, v_height, v_scale;
static atomic_int v_on_screen;
static atomic_long v_number = -1;

void vf_set_placer(const vf_placer *p) { placer = p; }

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

static CGFloat video_chrome(void) { return vwin.frame.size.height - vview.frame.size.height; }

// Tell place.rs when the person moved or resized the window since it was placed.
static void video_note_moved(void) {
  if (!vwin || v_full || NSIsEmptyRect(v_placed)) return;
  NSRect f = vwin.frame, p = v_placed;
  BOOL resized = fabs(f.size.width - p.size.width) > 1 || fabs(f.size.height - p.size.height) > 1;
  if (!resized && fabs(f.origin.x - p.origin.x) <= 1 && fabs(NSMaxY(f) - NSMaxY(p)) <= 1) return;
  placer->moved(f, video_chrome(), resized);
  v_placed = f;
}

// Give the window the video's shape. Nothing moves when it has it already.
static void video_shape(double aspect) {
  if (!vwin || !placer) return;
  if (aspect <= 0) aspect = v_aspect > 0 ? v_aspect : v_size.width / v_size.height;
  if (v_full) {
    v_next_aspect = aspect;
    return;
  }
  if (v_aspect > 0 && fabs(aspect / v_aspect - 1) < 0.01) return;
  video_note_moved();
  v_aspect = aspect;
  NSRect results = win.frame, screens[16];
  BOOL open = win.visible && !win.miniaturized;
  NSScreen *first = (open ? win.screen : nil) ?: NSScreen.mainScreen;
  int n = 0;
  if (first) screens[n++] = first.visibleFrame;
  for (NSScreen *s in NSScreen.screens)
    if (s != first && n < 16) screens[n++] = s.visibleFrame;
  NSRect f = placer->frame(aspect, v_size.width * v_size.height, video_chrome(), open ? &results : NULL, screens, n);
  vwin.contentAspectRatio = NSMakeSize(aspect * 1000, 1000);
  [vwin setFrame:f display:YES];
  v_placed = vwin.frame;
}

static void video_close_now(void);

// The video's window. It is a panel because macOS lets only a panel that does not activate its app be over another app's
// full-screen window (measured on macOS 26: an ordinary window never is, whatever its collection behaviour; a panel
// follows the style bit when it changes later). Until it is kept on top it behaves as the ordinary window it was.
@interface VFVideoWindow : NSPanel
@end
@implementation VFVideoWindow
- (BOOL)canBecomeMainWindow {
  return YES;
}
- (void)setTitle:(NSString *)t {
  [super setTitle:t];
  [NSApp changeWindowsItem:self title:t filename:NO];  // AppKit lists no panel in the Window menu by itself
}
- (NSAccessibilitySubrole)accessibilitySubrole {
  return NSAccessibilityStandardWindowSubrole;
}
- (void)cancelOperation:(id)sender {  // Esc closes a panel: here it only leaves full screen, as in any window
  if (self.styleMask & NSWindowStyleMaskFullScreen) [self toggleFullScreen:sender];
}
@end

// Keep on Top of All Windows: one level above the one that apps use for windows they keep on top (NSFloatingWindowLevel),
// so it is also above those, and under everything the system needs (its alerts and permission questions are modal
// panels, level 8; the Dock 20, the menu bar 24, menus 101, the lock screen far above). docs/windows.md.
static const NSWindowLevel kOnTop = kCGFloatingWindowLevel + 1;
static BOOL v_top;  // the option

@interface NSWindow (VFPreventsActivation)
- (void)_setPreventsActivation:(BOOL)b;
@end

static void apply_on_top(void) {  // main thread
  if (!vwin) return;
  // In its own full screen the window is an ordinary one: a window of every desktop cannot have a desktop of its own.
  BOOL on = v_top && !v_full;
  if (on) vwin.styleMask |= NSWindowStyleMaskNonactivatingPanel;
  else vwin.styleMask &= ~NSWindowStyleMaskNonactivatingPanel;
  // Some macOS versions are reported not to tell the window server when that bit changes later; not seen on macOS 26.
  if ([vwin respondsToSelector:@selector(_setPreventsActivation:)]) [vwin _setPreventsActivation:on];
  vwin.level = on ? kOnTop : NSNormalWindowLevel;
  vwin.collectionBehavior =
      NSWindowCollectionBehaviorFullScreenPrimary |
      (on ? NSWindowCollectionBehaviorCanJoinAllSpaces | NSWindowCollectionBehaviorCanJoinAllApplications
          : NSWindowCollectionBehaviorManaged | NSWindowCollectionBehaviorParticipatesInCycle);
}

void vf_video_on_top(int on) {
  on_main(^{
    v_top = on != 0;
    apply_on_top();
  });
}

@interface VFVideoDelegate : NSObject <NSWindowDelegate>
@end
@implementation VFVideoDelegate
- (void)windowWillEnterFullScreen:(NSNotification *)n {
  video_note_moved();
  v_full = YES;
  apply_on_top();
}
- (void)windowDidEnterFullScreen:(NSNotification *)n {
  if (v_closing) [vwin toggleFullScreen:nil];
}
- (void)windowDidExitFullScreen:(NSNotification *)n {
  v_full = NO;
  apply_on_top();
  double next = v_next_aspect;
  v_next_aspect = 0;
  if (v_closing) video_close_now();
  else if (next > 0) video_shape(next);
}
- (void)windowDidFailToEnterFullScreen:(NSWindow *)w {
  v_full = NO;
  apply_on_top();
  if (v_closing) video_close_now();
}
- (NSSize)window:(NSWindow *)w willUseFullScreenContentSize:(NSSize)s {
  return s;  // the whole screen, whatever the video's shape
}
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
static NSMenu *submenu_of(NSMenu *m, NSString *tag);

// The sign over the picture while nothing is heard: a button that turns the sound on, or "No sound track". Still pixels
// on a small layer of their own, drawn once when they appear; no blur behind them (it would be drawn again with every
// frame) and no timer. It takes one click, also in an inactive window, and never the keyboard (Space stays Play/Pause).
@interface VFSign : NSButton
@end
@implementation VFSign
- (BOOL)acceptsFirstMouse:(NSEvent *)e {
  return YES;
}
@end
static VFSign *vsign;
static NSLayoutConstraint *vsign_low;  // its distance from the bottom
static BOOL vbar_shown;
static CGFloat sign_low(void) { return vbar_shown ? -72 : -16; }
static int vsign_state;  // 0 none, 1 sound off, 2 no sound track

// The line under the title: about the sound's language or the account, never over the picture.
static NSTitlebarAccessoryViewController *vnotice;
static NSTextField *vnotice_text;
static NSString *vnotice_now;     // what it says, kept apart from the window, which is made anew for a video after a stop
static NSString *vnotice_closed;  // the text the person closed; the same one does not come back
static BOOL vnotice_sound;        // it is about the sound, so the languages are offered beside it
static BOOL vnotice_signin;       // signing in again would help, so that is offered
static NSButton *vnotice_pick, *vnotice_sign;

static void apply_notice(void);

@interface VFVideoControls : NSObject
@end
@implementation VFVideoControls
- (void)soundOn:(id)sender {
  if (vsign_state == 1 && on_command) on_command("sound:on");
}
- (void)languages:(NSButton *)b {
  NSMenu *m = submenu_of(ctx_menu, @"menu:audio");
  [m popUpMenuPositioningItem:nil atLocation:NSMakePoint(0, b.isFlipped ? NSMaxY(b.bounds) + 4 : -4) inView:b];
}
- (void)signIn:(id)sender {
  if (on_command) on_command("signin");
}
- (void)closeNotice:(id)sender {
  vnotice_closed = vnotice_now;
  apply_notice();
}
@end
static VFVideoControls *vcontrols;

static void apply_sign(void) {  // main thread
  if (!vwin || (!vsign && !vsign_state)) return;
  if (!vsign) {
    if (!vcontrols) vcontrols = [VFVideoControls new];
    vsign = [VFSign buttonWithTitle:@"" target:vcontrols action:@selector(soundOn:)];
    vsign.bordered = NO;
    vsign.refusesFirstResponder = YES;
    vsign.wantsLayer = YES;
    vsign.layer.backgroundColor = [NSColor colorWithWhite:0 alpha:0.6].CGColor;
    vsign.layer.cornerRadius = 18;
    vsign.contentTintColor = NSColor.whiteColor;
    vsign.translatesAutoresizingMaskIntoConstraints = NO;
    [vview addSubview:vsign];
    [NSLayoutConstraint activateConstraints:@[
      [vsign.leadingAnchor constraintEqualToAnchor:vview.leadingAnchor constant:16],
      (vsign_low = [vsign.bottomAnchor constraintEqualToAnchor:vview.bottomAnchor constant:sign_low()]), [vsign.heightAnchor constraintEqualToConstant:36],
      [vsign.widthAnchor constraintGreaterThanOrEqualToConstant:36]
    ]];
  }
  BOOL off = vsign_state == 1;
  NSString *label = off ? @"Turn the sound on" : @"No sound track";
  if (off) {
    vsign.image = [[NSImage imageWithSystemSymbolName:@"speaker.slash.fill" accessibilityDescription:label]
        imageWithSymbolConfiguration:[NSImageSymbolConfiguration configurationWithPointSize:16 weight:NSFontWeightMedium]];
    vsign.imagePosition = NSImageOnly;
  } else {
    vsign.image = nil;
    vsign.imagePosition = NSNoImage;
    vsign.attributedTitle = [[NSAttributedString alloc] initWithString:@"  No sound track  " attributes:@{
      NSFontAttributeName : [NSFont systemFontOfSize:13 weight:NSFontWeightMedium],
      NSForegroundColorAttributeName : NSColor.whiteColor
    }];
  }
  vsign.toolTip = off ? @"The sound is off. Click to turn it on." : nil;
  vsign.accessibilityLabel = label;
  vsign.hidden = vsign_state == 0 || (off && vbar_shown);  // the bar's sound button says and does the same
}

void vf_bar_shown(BOOL shown) {
  vbar_shown = shown;
  vsign_low.constant = sign_low();
  apply_sign();
}

void vf_video_sound(int state) {
  on_main(^{
    vsign_state = state;
    vf_bar_no_sound(state == 2);
    apply_sign();
  });
}

// How far a jump went, on the side it went to, for a moment: made for the first jump of a video, hidden in between.
static NSTextField *vjump;
static NSLayoutConstraint *vjump_side[2];
static int vjump_shown;  // counts, so an older timer does not hide a newer text

void vf_video_jump(const char *text, int forward) {
  NSString *t = text ? [NSString stringWithUTF8String:text] : nil;
  on_main(^{
    if (!vwin || v_closing || !t) return;
    if (!vjump) {
      vjump = [NSTextField labelWithString:@""];
      vjump.font = [NSFont monospacedDigitSystemFontOfSize:20 weight:NSFontWeightSemibold];
      vjump.textColor = NSColor.whiteColor;
      vjump.alignment = NSTextAlignmentCenter;
      vjump.wantsLayer = YES;
      vjump.layer.backgroundColor = [NSColor colorWithWhite:0 alpha:0.6].CGColor;
      vjump.layer.cornerRadius = 8;
      vjump.translatesAutoresizingMaskIntoConstraints = NO;
      [vview addSubview:vjump];
      for (int side = 0; side < 2; side++)
        vjump_side[side] = [NSLayoutConstraint constraintWithItem:vjump attribute:NSLayoutAttributeCenterX relatedBy:NSLayoutRelationEqual
                                                           toItem:vview attribute:NSLayoutAttributeCenterX multiplier:side ? 1.6 : 0.4 constant:0];
      [vjump.centerYAnchor constraintEqualToAnchor:vview.centerYAnchor].active = YES;
    }
    vjump.stringValue = [NSString stringWithFormat:@" %@ ", t];
    vjump_side[!forward].active = NO;
    vjump_side[!!forward].active = YES;
    vjump.hidden = NO;
    int now = ++vjump_shown;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 900 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
      if (now == vjump_shown) vjump.hidden = YES;
    });
  });
}

static void make_notice(void) {  // main thread
  if (!vcontrols) vcontrols = [VFVideoControls new];
  vnotice_text = [NSTextField labelWithString:@""];
  vnotice_text.font = [NSFont systemFontOfSize:NSFont.smallSystemFontSize];
  vnotice_text.textColor = NSColor.secondaryLabelColor;
  vnotice_text.lineBreakMode = NSLineBreakByTruncatingTail;
  [vnotice_text setContentCompressionResistancePriority:1 forOrientation:NSLayoutConstraintOrientationHorizontal];
  NSButton *pick = [NSButton buttonWithTitle:@"Audio Language…" target:vcontrols action:@selector(languages:)];
  NSButton *close = [NSButton buttonWithTitle:@"Close" target:vcontrols action:@selector(closeNotice:)];
  NSButton *sign = [NSButton buttonWithTitle:@"Sign In…" target:vcontrols action:@selector(signIn:)];
  vnotice_pick = pick;
  vnotice_sign = sign;
  for (NSButton *b in @[ sign, pick, close ]) {
    b.controlSize = NSControlSizeSmall;
    b.font = [NSFont systemFontOfSize:NSFont.smallSystemFontSize];
    b.refusesFirstResponder = YES;
  }
  NSStackView *row = [NSStackView stackViewWithViews:@[ vnotice_text, sign, pick, close ]];
  row.edgeInsets = NSEdgeInsetsMake(2, 12, 6, 12);
  row.frame = NSMakeRect(0, 0, 400, 30);
  vnotice = [NSTitlebarAccessoryViewController new];
  vnotice.view = row;
  vnotice.layoutAttribute = NSLayoutAttributeBottom;
  [vwin addTitlebarAccessoryViewController:vnotice];
}

// Show the line, or take it away. The window grows or shrinks by its height, so the picture keeps its size and shape; its
// top edge stays, unless the bottom would leave the screen.
static void apply_notice(void) {  // main thread
  BOOL show = vnotice_now && ![vnotice_now isEqualToString:vnotice_closed];
  if (!vwin || (!show && !vnotice)) return;
  video_note_moved();
  NSSize picture = vview.frame.size;
  CGFloat before = video_chrome(), top = NSMaxY(vwin.frame);
  if (!vnotice) make_notice();
  if (show) {
    vnotice_text.stringValue = vnotice_now;
    vnotice_text.toolTip = vnotice_now;
    vnotice_pick.hidden = !vnotice_sound;
    vnotice_sign.hidden = !vnotice_signin;
  }
  vnotice.hidden = !show;
  [vwin layoutIfNeeded];
  if (!v_full && fabs(video_chrome() - before) > 0.5) {
    NSRect f = vwin.frame, screen = (vwin.screen ?: NSScreen.mainScreen).visibleFrame;
    f.size.height = picture.height + video_chrome();
    f.origin.y = top - f.size.height;
    if (f.origin.y < NSMinY(screen)) f.origin.y = NSMinY(screen);
    [vwin setFrame:f display:YES];
    if (!NSIsEmptyRect(v_placed)) v_placed = vwin.frame;  // the app did this, not the person
  }
  video_view_changed();
}

// A line under the window's title, with the languages to choose from when it is about the `sound`, and Sign In when that
// would help ("" takes it away; NULL
// too, for a new video, where a line the person closed may come back). Without a window it waits for the next one.
void vf_video_notice(const char *text, int sound, int signin) {
  NSString *t = text && *text ? [NSString stringWithUTF8String:text] : nil;
  BOOL new_video = text == NULL;
  on_main(^{
    if (new_video) vnotice_closed = nil;
    vnotice_now = t;
    vnotice_sound = sound != 0;
    vnotice_signin = signin != 0;
    apply_notice();
  });
}

// A language's name in the system's language, or NULL. The caller frees it with vf_free. Any thread.
char *vf_language_name(const char *code) {
  @autoreleasepool {
    NSString *c = code ? [NSString stringWithUTF8String:code] : nil;
    if (!c.length) return NULL;
    NSLocale *l = [NSLocale localeWithLocaleIdentifier:NSLocale.preferredLanguages.firstObject ?: @"en"];
    NSString *n = [l localizedStringForLocaleIdentifier:c];
    if (!n.length) return NULL;
    // Some languages write these names small; a menu item starts with a capital.
    NSRange first = [n rangeOfComposedCharacterSequenceAtIndex:0];
    n = [[[n substringWithRange:first] uppercaseStringWithLocale:l] stringByAppendingString:[n substringFromIndex:NSMaxRange(first)]];
    return strdup(n.UTF8String);
  }
}

static void menu_sound(void);

static void make_video_window(void) {  // main thread
  vwin = [[VFVideoWindow alloc] initWithContentRect:NSMakeRect(80, 200, v_size.width, v_size.height)
                                          styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable |
                                                    NSWindowStyleMaskResizable
                                            backing:NSBackingStoreBuffered
                                              defer:YES];
  vwin.hidesOnDeactivate = NO;
  vwin.excludedFromWindowsMenu = NO;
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
  [view addSubview:vf_bar_make(view.bounds, ctx_menu)];
  menu_sound();
  [vwin makeFirstResponder:view];
  v_aspect = 0;
  v_placed = NSZeroRect;
  apply_on_top();
  apply_sign();
  apply_notice();
}

// A video is starting: open its window, or keep the one that is open, and bring it to the front with the keyboard.
// aspect: the video's shape, 0 when not known yet.
void vf_video_open(const char *title, double aspect) {
  NSString *t = title && *title ? [NSString stringWithUTF8String:title] : nil;
  on_main(^{
    if (!can_host()) return;  // the player shows a window of its own
    v_closing = NO;
    if (!vwin) make_video_window();
    if (t) vwin.title = t;
    video_shape(aspect);
    vf_video_front();
    video_view_changed();
  });
}

// The player shows its picture in context `ctx` (0 keeps what the window shows). The window comes to the front only when
// it was not open: someone may have gone back to the results while the video loaded.
void vf_video_show(uint32_t ctx, const char *title, double aspect) {
  NSString *t = title && *title ? [NSString stringWithUTF8String:title] : nil;
  on_main(^{
    BOOL opened = vwin != nil;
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
    video_shape(aspect);
    if (!opened) vf_video_front();
    video_view_changed();
  });
}

// The picture's shape, once its first frame is there or when it changes.
void vf_video_shape(double aspect) {
  on_main(^{
    video_shape(aspect);
  });
}

// Bring the video window forward, with the keyboard. One that is kept on top is seen anyway, so it does not take the
// keyboard from the app somebody types in.
void vf_video_front(void) {
  on_main(^{
    if (!vwin) return;
    if (vwin.miniaturized) [vwin deminiaturize:nil];
    if (v_top && !v_full && !NSApp.active) return [vwin orderFrontRegardless];
    [vwin makeKeyAndOrderFront:nil];
    activate_app();
  });
}

static void video_close_now(void) {  // main thread
  v_closing = NO;
  if (!vwin) return;
  video_note_moved();
  v_full = NO;
  placer->save();
  vwin.delegate = nil;
  [NSApp removeWindowsItem:vwin];
  [vwin orderOut:nil];
  vf_bar_end();
  vwin.contentView = nil;
  vwin = nil;
  vview = nil;
  vmessage = nil;
  vdelegate = nil;
  vjump = nil;
  vjump_side[0] = vjump_side[1] = nil;
  vsign_low = nil;
  vsign = nil;  // the next video's window gets its own
  vsign_state = 0;
  vnotice = nil;
  vnotice_text = nil;
  vnotice_now = vnotice_closed = nil;
  atomic_store(&v_on_screen, 0);
  atomic_store(&v_number, -1);
  // Give back the pages the window's drawing left free while the video played (malloc keeps them otherwise).
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
    malloc_zone_pressure_relief(NULL, 0);
  });
}

// Close the video window and let go of the player's context (the player has stopped or is about to).
void vf_video_hide(void) {
  on_main(^{
    [vhost removeFromSuperlayer];
    vhost = nil;
    vhost_ctx = 0;
    if (!vwin.visible || !v_full) return video_close_now();
    // A window closed in full screen leaves its empty space behind, so it leaves full screen first.
    v_closing = YES;
    if (vwin.styleMask & NSWindowStyleMaskFullScreen) [vwin toggleFullScreen:nil];
  });
}

// A short line of text over the video (NULL or "" hides it).
void vf_video_message(const char *text) {
  NSString *t = text && *text ? [NSString stringWithUTF8String:text] : nil;
  on_main(^{
    if (!vwin || v_closing) return;  // about a video that has ended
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

static NSMenu *submenu_of(NSMenu *m, NSString *tag) {
  for (NSMenuItem *i in m.itemArray)
    if ([i.representedObject isEqual:tag]) return i.submenu;
  return nil;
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
  for (NSArray<NSString *> *j in @[ @[ @"Jump Back 10 Seconds", @"jump:back", @"[" ], @[ @"Jump Forward 10 Seconds", @"jump:forward", @"]" ] ]) {
    NSMenuItem *i = mitem(j[0], j[1]);
    i.keyEquivalent = j[2];
    i.keyEquivalentModifierMask = 0;
    // As written: VFView has its own rule for keyboards without these keys.
    i.allowsAutomaticKeyEquivalentLocalization = NO;
    i.allowsAutomaticKeyEquivalentMirroring = NO;
    [m addItem:i];
  }
  mchoices(msub(m, @"Jump Step", @"menu:jump"), @"jump_step_s",
           @[ @[ @"2", @"2 Seconds" ], @[ @"5", @"5 Seconds" ], @[ @"10", @"10 Seconds" ], @[ @"15", @"15 Seconds" ], @[ @"30", @"30 Seconds" ],
              @[ @"60", @"60 Seconds" ], @[ @"300", @"5 Minutes" ] ]);
  [m addItem:NSMenuItem.separatorItem];
  mchoices(msub(m, @"Quality", @"menu:quality"), @"quality",
           @[ @[ @"auto", @"Auto" ], @[ @"2160", @"2160p (4K)" ], @[ @"1440", @"1440p" ], @[ @"1080", @"1080p" ], @[ @"720", @"720p" ],
              @[ @"480", @"480p" ], @[ @"360", @"360p" ] ]);
  mchoices(msub(m, @"Frame Rate", @"menu:fps"), @"fps", @[ @[ @"auto", @"Auto" ], @[ @"30", @"Up to 30 fps" ] ]);
  mchoices(msub(m, @"Codec", @"menu:codec"), @"codec", @[ @[ @"auto", @"Auto" ], @[ @"av1", @"AV1" ], @[ @"vp9", @"VP9" ], @[ @"h264", @"H.264" ] ]);
  [m addItem:mitem(@"Audio Only", @"set:audio_only=toggle")];
  [m addItem:NSMenuItem.separatorItem];
  msub(m, @"Audio Language", @"menu:audio");
  NSMenuItem *mute = mitem(@"Mute", @"set:mute=toggle");
  mute.keyEquivalent = @"m";
  mute.keyEquivalentModifierMask = 0;
  [m addItem:mute];
  mchoices(msub(m, @"Volume", @"menu:volume"), @"volume",
           @[ @[ @"1", @"100%" ], @[ @"0.75", @"75%" ], @[ @"0.5", @"50%" ], @[ @"0.25", @"25%" ], @[ @"0.1", @"10%" ] ]);
  mchoices(msub(m, @"Speed", @"menu:speed"), @"speed",
           @[ @[ @"0.5", @"0.5×" ], @[ @"0.75", @"0.75×" ], @[ @"1", @"Normal" ], @[ @"1.25", @"1.25×" ], @[ @"1.5", @"1.5×" ], @[ @"2", @"2×" ] ]);
  [m addItem:NSMenuItem.separatorItem];
  mchoices(msub(m, @"Buffer", @"menu:buffer"), @"buffer",
           @[ @[ @"small", @"Small (least memory)" ], @[ @"normal", @"Normal" ], @[ @"large", @"Large (for slow networks)" ] ]);
  [m addItem:mitem(@"Hardware Decoding", @"set:hw_decode=toggle")];
  [m addItem:NSMenuItem.separatorItem];
  NSMenuItem *page = mitem(vf_open_title, @"browser");
  page.keyEquivalent = @"o";
  [m addItem:page];
  NSMenuItem *top = mitem(@"Keep on Top of All Windows", @"set:keep_on_top=toggle");
  top.keyEquivalent = @"t";
  top.keyEquivalentModifierMask = NSEventModifierFlagControl | NSEventModifierFlagCommand;
  [m addItem:top];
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

// The languages of this video's sound: [command, title, playing] each. Built again only when they change, so an open
// menu keeps its highlighted item while the state is refreshed.
static void fill_audio(NSMenu *m) {
  NSArray *l = [mstate[@"audio"] isKindOfClass:NSArray.class] ? mstate[@"audio"] : @[];
  BOOL same = m.numberOfItems == (NSInteger)l.count;
  for (NSUInteger k = 0; same && k < l.count; k++) {
    NSMenuItem *i = [m itemAtIndex:k];
    same = [i.representedObject isEqual:l[k][0]] && [i.title isEqualToString:l[k][1]];
  }
  if (!same) {
    [m removeAllItems];
    for (NSArray *t in l) [m addItem:mitem(t[1], t[0])];
  }
  for (NSUInteger k = 0; k < l.count; k++) [m itemAtIndex:k].state = [l[k][2] boolValue] ? NSControlStateValueOn : NSControlStateValueOff;
}

static void apply_state(NSMenu *m) {  // main thread
  NSDictionary *opts = [mstate[@"options"] isKindOfClass:NSDictionary.class] ? mstate[@"options"] : @{};
  NSDictionary *titles = [mstate[@"titles"] isKindOfClass:NSDictionary.class] ? mstate[@"titles"] : @{};
  for (NSMenuItem *i in m.itemArray) {
    NSString *cmd = [i.representedObject isKindOfClass:NSString.class] ? i.representedObject : nil;
    if (!cmd) continue;
    if (i.submenu) {
      if ([cmd isEqualToString:@"stats"]) fill_stats(i.submenu);
      else if ([cmd isEqualToString:@"menu:audio"]) {
        fill_audio(i.submenu);
        i.hidden = i.submenu.numberOfItems == 0;  // one language, or none known: nothing to choose
      }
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
  if (!on_command || ![i.representedObject isKindOfClass:NSString.class]) return;
  NSString *c = i.representedObject;
  NSEvent *e = NSApp.currentEvent;
  BOOL jump = [c hasPrefix:@"jump:"] || [c hasPrefix:@"seek:"];
  if (jump && e.type == NSEventTypeKeyDown && e.isARepeat) c = [c stringByAppendingString:@":held"];
  on_command(c.UTF8String);
}
- (BOOL)validateMenuItem:(NSMenuItem *)i {
  NSString *c = [i.representedObject isKindOfClass:NSString.class] ? i.representedObject : @"";
  if ([c hasPrefix:@"info:"]) return NO;
  if ([c hasPrefix:@"audio:"]) return [mstate[@"loaded"] boolValue];
  if ([c isEqualToString:@"browser"]) return [mstate[@"has_page"] boolValue];
  // Space, the arrows, [, ] and M are plain keys: as shortcuts they act only while the video window has the keyboard, so they
  // still type into the search field and move in the table.
  if (i.keyEquivalent.length && !i.keyEquivalentModifierMask && NSApp.currentEvent.type == NSEventTypeKeyDown && !vwin.isKeyWindow) return NO;
  if ([c isEqualToString:@"toggle"] || [c hasPrefix:@"seek:"] || [c hasPrefix:@"jump:"]) return [mstate[@"loaded"] boolValue];
  return YES;
}
// The results window from anywhere, as it was left; built now when a video was started without it.
- (void)showResults:(id)sender {
  vf_library_enable();
  vf_window_show(NULL);
}
- (void)showSearch:(id)sender {
  [self showResults:sender];
  vf_library_focus_search();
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
    menu_sound();
    if (bar_playback) apply_state(bar_playback);
    if (ctx_menu) apply_state(ctx_menu);
  });
}

static void menu_sound(void) {  // the bar shows the same volume and mute as the menus
  NSDictionary *o = [mstate[@"options"] isKindOfClass:NSDictionary.class] ? mstate[@"options"] : nil;
  if (o) vf_bar_volume([o[@"volume"] doubleValue], [o[@"mute"] boolValue]);
}

static void add_menu(NSMenu *bar, NSMenu *m) {
  NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:m.title action:nil keyEquivalent:@""];
  i.submenu = m;
  [bar addItem:i];
}

// Without sign-in nothing stands in the menus that could not work.
BOOL vf_signin_offered;
void vf_offer_signin(int on) { vf_signin_offered = on != 0; }
NSString *vf_open_title = @"Open in Chrome";
void vf_browser_name(const char *name) { vf_open_title = [@"Open in " stringByAppendingString:[NSString stringWithUTF8String:name] ?: @"Browser"]; }

// The app's menu bar: the app menu (About, the library items once the window has them, Hide, Quit), Edit (for the
// search field), Playback, and Window.
static void build_main_menu(NSString *name) {
  menus = [VFMenus new];
  NSMenu *bar = [NSMenu new];
  NSMenu *app = [[NSMenu alloc] initWithTitle:name];
  [app addItemWithTitle:[@"About " stringByAppendingString:name] action:@selector(orderFrontStandardAboutPanel:) keyEquivalent:@""];
  [app addItemWithTitle:@"Search\u2026" action:@selector(showSearch:) keyEquivalent:@"f"].target = menus;
  if (vf_signin_offered) [app addItem:mitem(@"Sign In to YouTube\u2026", @"signin")];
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
  [window addItemWithTitle:@"Search Results" action:@selector(showResults:) keyEquivalent:@""].target = menus;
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

// ---- How long the output device takes to make a sample heard after it was handed over (player process). Bluetooth
// headphones take 150 to 300 ms, and GStreamer's audio clock leaves it out: osxaudiosink counts up to the time stamp of
// the render callback, "the time at which the first frame in the data will be passed to the hardware" (AudioHardware.h).
// "The total latency for the stream is the device latency summed with the stream latency" (AudioHardwareBase.h). Read
// when the output is chosen, and again when Core Audio says one of the two, the sample rate or the streams changed.
static atomic_llong o_delay_ns;
static AudioObjectID o_dev, o_stream;  // o_queue only
static dispatch_queue_t o_queue;
static AudioObjectPropertyListenerBlock o_changed;
static const AudioObjectPropertyAddress o_dev_props[] = {
    {kAudioDevicePropertyLatency, kAudioObjectPropertyScopeOutput, kAudioObjectPropertyElementMain},
    {kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain},
    {kAudioDevicePropertyStreams, kAudioObjectPropertyScopeOutput, kAudioObjectPropertyElementMain}};
static const AudioObjectPropertyAddress o_stream_prop = {kAudioStreamPropertyLatency, kAudioObjectPropertyScopeGlobal,
                                                         kAudioObjectPropertyElementMain};

static UInt32 audio_u32(AudioObjectID o, const AudioObjectPropertyAddress *a) {  // the first value of a list
  UInt32 v = 0, size = 0;
  if (!o || AudioObjectGetPropertyDataSize(o, a, 0, NULL, &size) != noErr || size < sizeof v) return 0;
  size = sizeof v;
  return AudioObjectGetPropertyData(o, a, 0, NULL, &size, &v) == noErr ? v : 0;
}

static void output_read(void) {  // o_queue
  AudioObjectID stream = audio_u32(o_dev, &o_dev_props[2]);
  if (stream != o_stream) {
    if (o_stream) AudioObjectRemovePropertyListenerBlock(o_stream, &o_stream_prop, o_queue, o_changed);
    o_stream = stream;
    if (o_stream) AudioObjectAddPropertyListenerBlock(o_stream, &o_stream_prop, o_queue, o_changed);
  }
  double rate = 0;
  UInt32 size = sizeof rate;
  if (!o_dev || AudioObjectGetPropertyData(o_dev, &o_dev_props[1], 0, NULL, &size, &rate) != noErr || rate <= 0) {
    atomic_store(&o_delay_ns, 0);
    return;
  }
  double s = ((double)audio_u32(o_dev, &o_dev_props[0]) + audio_u32(o_stream, &o_stream_prop)) / rate;
  atomic_store(&o_delay_ns, (long long)(MIN(s, 2.0) * 1e9));  // more than 2 s is a wrong answer, not a delay
}

// Follow this device's delay (0: none, no delay). Returns once it has been read.
void vf_output_follow(uint32_t dev) {
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    o_queue = dispatch_queue_create("output-delay", DISPATCH_QUEUE_SERIAL);
    o_changed = ^(UInt32 n, const AudioObjectPropertyAddress *addrs) {
      output_read();
    };
  });
  dispatch_sync(o_queue, ^{
    if (dev != o_dev) {
      for (int i = 0; i < 3; i++) {
        if (o_dev) AudioObjectRemovePropertyListenerBlock(o_dev, &o_dev_props[i], o_queue, o_changed);
        if (dev) AudioObjectAddPropertyListenerBlock(dev, &o_dev_props[i], o_queue, o_changed);
      }
      o_dev = dev;
    }
    output_read();
  });
}

int64_t vf_output_delay_ns(void) { return atomic_load(&o_delay_ns); }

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
    win.excludedFromWindowsMenu = !accessory;  // the Window menu has an item of its own for it, open or closed
    NSView *view = [[accessory ? VFView.class : VFContent.class alloc] initWithFrame:NSMakeRect(0, 0, w, h)];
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
    if (placer) {  // the window may still be on its way out of full screen
      video_note_moved();
      placer->save();
    }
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
    if (win.miniaturized) [win deminiaturize:nil];
    [win makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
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
    // Over listed rows a line in the middle could not be read: the library says it above the table instead.
    BOOL elsewhere = vf_library_says(t);
    message.stringValue = t ?: @"";
    message.hidden = (t == nil) || elsewhere;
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
    CGSize d = CMVideoFormatDescriptionGetPresentationDimensions(fmt, true, true);
    if (on_event && d.width > 0 && d.height > 0) on_event(VF_EV_SHAPE, d.width / d.height);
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

// ---- For library.m: the app's own window and its ways back to Rust (presenter.h).
NSWindow *vf_app_window(void) { return win; }
NSView *vf_app_content(void) { return content; }
void vf_app_message_hide(void) { message.hidden = YES; }
void vf_send_event(int event, double value) {
  if (on_event) on_event(event, value);
}
void vf_send_command(NSString *cmd) {
  if (on_command) on_command(cmd.UTF8String);
}
NSMenuItem *vf_menu_item(NSString *title, NSString *cmd) { return mitem(title, cmd); }
void vf_on_main(dispatch_block_t b) { on_main(b); }
void vf_on_main_sync(dispatch_block_t b) { on_main_sync(b); }

void vf_activate(int pid) {
  NSRunningApplication *a = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
  if (!a) return;
  if (NSApp) on_main(^{ [NSApp yieldActivationToApplication:a]; });
  [a activateWithOptions:NSApplicationActivateAllWindows];
}

// Another app to the front, when this one is there: someone who went on to a third app meanwhile is left alone.
void vf_activate_app(const char *bundle_id) {
  NSString *b = [NSString stringWithUTF8String:bundle_id];
  on_main(^{
    NSRunningApplication *a = [NSRunningApplication runningApplicationsWithBundleIdentifier:b].firstObject;
    if (!a || !NSApp.active) return;
    if (@available(macOS 14, *)) [NSApp yieldActivationToApplication:a];
    [a activateWithOptions:0];
  });
}

// The display of the window with the keyboard (app process).
uint32_t vf_key_display(void) {
  __block uint32_t d = 0;
  vf_on_main_sync(^{ d = [(NSApp.keyWindow ?: NSApp.mainWindow).screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue]; });
  return d;
}

// Where the sign-in window goes: in the middle of `display`, else of the built-in one, else of the main one.
void vf_signin_frame(uint32_t display, double *frame) {
  CGDirectDisplayID all[16], on = CGMainDisplayID();
  uint32_t n = 0;
  CGGetActiveDisplayList(16, all, &n);
  for (uint32_t i = 0; i < n; i++)
    if (display ? all[i] == display : CGDisplayIsBuiltin(all[i])) on = all[i];
  CGRect b = CGDisplayBounds(on);
  double w = fmin(1000, b.size.width), h = fmin(900, b.size.height - 90);
  frame[0] = b.origin.x + (b.size.width - w) / 2;
  frame[1] = b.origin.y + 40;
  frame[2] = w;
  frame[3] = h;
}
