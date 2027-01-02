// Another app, for tests only (on-top.ts): an ordinary window with a text field, a window it keeps on top, and, when
// asked, a modal panel. One command per line on standard input, one JSON answer per line.
//   front    comes to the front with the keyboard in its text field
//   full     its ordinary window in or out of full screen
//   modal    shows or hides a panel at the level of alerts
//   state    whether it is active and has the keyboard, and every window on the screen now, front to back
//   spaces N the desktops (Spaces) window N is on
#import <Cocoa/Cocoa.h>
#include <dlfcn.h>

static NSWindow *plain, *floating, *modal;

static NSWindow *window(NSRect r, NSWindowLevel level, NSColor *c) {
  NSWindow *w = [[NSWindow alloc] initWithContentRect:r styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskResizable backing:NSBackingStoreBuffered defer:NO];
  w.releasedWhenClosed = NO;
  w.backgroundColor = c;
  w.level = level;
  return w;
}

static id run(NSString *line) {
  if ([line isEqualToString:@"front"]) {
    [floating orderFrontRegardless];
    [plain makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
  } else if ([line isEqualToString:@"full"]) {
    [plain toggleFullScreen:nil];
  } else if ([line isEqualToString:@"modal"]) {
    if (modal.visible) [modal orderOut:nil];
    else [modal orderFrontRegardless];
  } else if ([line hasPrefix:@"spaces "]) {
    int (*conn)(void) = (int (*)(void))dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
    CFArrayRef (*of)(int, int, CFArrayRef) = (CFArrayRef(*)(int, int, CFArrayRef))dlsym(RTLD_DEFAULT, "CGSCopySpacesForWindows");
    if (!conn || !of) return @{@"error" : @"not offered"};
    NSArray *s = (__bridge_transfer NSArray *)of(conn(), 7, (__bridge CFArrayRef)@[ @([line substringFromIndex:7].intValue) ]);
    return @{@"spaces" : s ?: @[]};
  }
  NSMutableArray *all = [NSMutableArray new];
  NSArray *l = (__bridge_transfer NSArray *)CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID);
  for (NSDictionary *w in l) [all addObject:@{@"number" : w[(id)kCGWindowNumber], @"level" : w[(id)kCGWindowLayer], @"pid" : w[(id)kCGWindowOwnerPID]}];
  return @{
    @"active" : @(NSApp.active), @"key" : @(plain.keyWindow), @"typing" : @([plain.firstResponder isKindOfClass:NSTextView.class]),
    @"full" : @((plain.styleMask & NSWindowStyleMaskFullScreen) != 0), @"plain" : @(plain.windowNumber), @"floating" : @(floating.windowNumber),
    @"modal" : @(modal.windowNumber), @"screen" : all
  };
}

int main(void) {
  [NSApplication sharedApplication];
  [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
  NSRect s = NSScreen.mainScreen.visibleFrame;
  plain = window(s, NSNormalWindowLevel, NSColor.darkGrayColor);
  plain.collectionBehavior = NSWindowCollectionBehaviorFullScreenPrimary;
  NSTextField *f = [[NSTextField alloc] initWithFrame:NSMakeRect(20, 20, 300, 24)];
  [plain.contentView addSubview:f];
  plain.initialFirstResponder = f;
  floating = window(s, NSFloatingWindowLevel, NSColor.brownColor);
  modal = window(s, NSModalPanelWindowLevel, NSColor.purpleColor);
  [NSThread detachNewThreadWithBlock:^{
    char buf[256];
    while (fgets(buf, sizeof buf, stdin)) {
      buf[strcspn(buf, "\n")] = 0;
      NSString *line = @(buf);
      dispatch_sync(dispatch_get_main_queue(), ^{
        NSData *d = [NSJSONSerialization dataWithJSONObject:run(line) options:0 error:nil];
        printf("%.*s\n", (int)d.length, (const char *)d.bytes);
        fflush(stdout);
      });
    }
    _exit(0);  // the test ended
  }];
  [NSApp run];
}
