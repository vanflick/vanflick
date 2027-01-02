// Drives the app's own window from inside it, for tests and measurements only: table-gui.ts and table-scroll.ts build it
// into a library that DYLD_INSERT_LIBRARIES loads into the app under test. Nothing of it is in the app. It needs no
// accessibility or screen-recording permission, and sends events through AppKit's own queue, so clicks, drags and keys
// take the same way as a person's.
//
// One command per line on the Unix socket in DRIVE_SOCKET, one JSON answer per line. Points are in the window's content,
// from its top left.
//   views                     every control with its frame, title and state
//   click X Y [flags] [n]     flags: shift, cmd, ctrl or - ; n: click count
//   drag X1 Y1 X2 Y2          down, twelve moves, up
//   text WORDS                types them into the focused field
//   enter WORDS               puts them into the search field and sends its action, as Return does; needs no keyboard focus
//   key CODE [flags]          one key (36 Return, 53 Escape, 125 down, ...)
//   appearance light|dark     the app's look
//   hover X Y | leave         the pointer moves over the video's bar, or leaves the picture
//   bar                       the bar over the picture: its layers, the line's pieces, what VoiceOver gets, its timers
//   axstep PART WAY           VoiceOver's increment (1), decrement (-1) or press (0) on a part of the bar
//   down X Y | move X Y | up X Y  a drag in steps
//   typed CODE CHARS PLAIN [flags]  one key as a layout gives it: what it types, and without modifiers; alt, held too
//   menu X Y                  the items of the menu a right-click there opens (the menu is not shown)
//   choose TITLE              an item of the last menu ("Columns|Likes" for a submenu's)
//   mainmenu MENU|ITEM        an item of the menu bar, when it is enabled
//   barmenu MENU              the items of a menu of the menu bar
//   sheet TEXT|BUTTON         types TEXT into the open sheet's field and presses BUTTON
//   ax                        the first rows as accessibility gives them: each row's cells with label, value and help
//   axkept                    the cells the last ax gave, read again: a client may hold them after the list has changed
//   axwalk                    walks every row and cell; how many, and what the walk cost
//   tip X Y                   the text of the tooltip area there, if there is one
//   shot PATH                 the window as drawn, as a PNG
//   scroll SECONDS            scrolls the list down and up, a step per display refresh; CPU and missed refreshes
//   resize W H | close | show | top (scrolls the list to its first row)
//   use video|app             the window the commands above are for (at first the app's own)
//   grab PATH                 the window as the window server shows it, picture and all, as a PNG
//   windows                   the results' and the video's window: place, state, title; and the displays
//   frame X Y W H             moves and resizes the window as if by hand (AppKit's coordinates)
//   send SELECTOR             an action to the window (toggleFullScreen:, performMiniaturize:, performClose:, ...)
//   behaviour N               gives the window this collection behaviour, to try what macOS does with it
//   reopen                    a click on the app's Dock icon
//   draws                     how often the table's rows and header were drawn since the last call (counted from the first)
//   picture                   the size of the window's content, without the title bar and what is under it
//   strip [BUTTON]            the text and buttons of the line under the title (null: none), or presses a button in it
#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
#include <dlfcn.h>
#include <libproc.h>
#include <objc/runtime.h>
#include <mach/mach_time.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <stdatomic.h>

static NSMenu *last_menu;
static NSMutableArray *kept_cells;

static BOOL use_video;

static NSWindow *video_window(void) {
  for (NSWindow *w in NSApp.windows)
    if ([w.delegate isKindOfClass:NSClassFromString(@"VFVideoDelegate")]) return w;
  return nil;
}
static NSWindow *main_window(void) {
  if (use_video && video_window()) return video_window();
  for (NSWindow *w in NSApp.windows)
    if ([w.contentView.subviews.firstObject isKindOfClass:NSClassFromString(@"VFLibrary")]) return w;
  for (NSWindow *w in NSApp.windows)
    if (w.styleMask & NSWindowStyleMaskTitled) return w;
  return nil;
}
static void each_view(NSView *v, void (^f)(NSView *)) {
  f(v);
  for (NSView *s in v.subviews) each_view(s, f);
}
static NSTableView *find_table(void) {
  __block NSTableView *t;
  each_view(main_window().contentView, ^(NSView *v) {
    if ([v isKindOfClass:NSTableView.class]) t = (NSTableView *)v;
  });
  return t;
}
static NSPoint in_window(double x, double y) { return NSMakePoint(x, main_window().contentView.bounds.size.height - y); }
static NSEventModifierFlags flags_of(NSString *s) {
  return ([s containsString:@"shift"] ? NSEventModifierFlagShift : 0) | ([s containsString:@"cmd"] ? NSEventModifierFlagCommand : 0) |
         ([s containsString:@"ctrl"] ? NSEventModifierFlagControl : 0);
}
static NSEvent *mouse(NSEventType t, NSPoint p, NSEventModifierFlags f, NSInteger n) {
  return [NSEvent mouseEventWithType:t
                            location:p
                       modifierFlags:f
                           timestamp:NSProcessInfo.processInfo.systemUptime
                        windowNumber:main_window().windowNumber
                             context:nil
                         eventNumber:0
                          clickCount:n
                            pressure:t == NSEventTypeLeftMouseUp ? 0 : 1];
}
static void post(NSEvent *e) { [NSApp postEvent:e atStart:NO]; }
static void post_key(NSWindow *w, NSString *s, unsigned short code, NSEventModifierFlags f) {
  for (NSNumber *t in @[ @(NSEventTypeKeyDown), @(NSEventTypeKeyUp) ])
    post([NSEvent keyEventWithType:t.unsignedIntegerValue
                          location:NSZeroPoint
                     modifierFlags:f
                         timestamp:NSProcessInfo.processInfo.systemUptime
                      windowNumber:w.windowNumber
                           context:nil
                        characters:s
       charactersIgnoringModifiers:s
                         isARepeat:NO
                           keyCode:code]);
}

static void fill(NSMenu *m) {
  if ([m.delegate respondsToSelector:@selector(menuNeedsUpdate:)]) [m.delegate menuNeedsUpdate:m];
  [m update];
}
static NSArray *items_of(NSMenu *m) {
  NSMutableArray *a = [NSMutableArray new];
  fill(m);
  for (NSMenuItem *i in m.itemArray) {
    if (i.separatorItem || i.hidden) continue;
    NSMutableDictionary *d = [@{@"title" : i.title, @"enabled" : @(i.enabled), @"on" : @(i.state == NSControlStateValueOn)} mutableCopy];
    if (i.submenu) d[@"items"] = items_of(i.submenu);
    if (i.toolTip) d[@"tip"] = i.toolTip;
    [a addObject:d];
  }
  return a;
}
static NSMenuItem *item_in(NSMenu *m, NSArray<NSString *> *path, NSUInteger at) {
  fill(m);
  for (NSMenuItem *i in m.itemArray)
    if ([i.title isEqualToString:path[at]]) return at + 1 < path.count ? (i.submenu ? item_in(i.submenu, path, at + 1) : nil) : i;
  return nil;
}

static id window_state(NSWindow *w) {
  if (!w) return NSNull.null;
  NSRect f = w.frame, c = w.contentView.frame;
  return @{
    @"x" : @(f.origin.x), @"y" : @(f.origin.y), @"w" : @(f.size.width), @"h" : @(f.size.height), @"content_w" : @(c.size.width),
    @"content_h" : @(c.size.height), @"visible" : @(w.visible), @"key" : @(w.keyWindow), @"minimised" : @(w.miniaturized),
    @"full" : (w.styleMask & NSWindowStyleMaskFullScreen) ? @YES : @NO, @"title" : w.title, @"number" : @(w.windowNumber), @"level" : @(w.level),
    @"behaviour" : @(w.collectionBehavior)
  };
}

static atomic_long draws;
static void count_draws(NSString *name) {
  Method m = class_getInstanceMethod(NSClassFromString(name), @selector(drawRect:));
  void (*was)(id, SEL, NSRect) = (void (*)(id, SEL, NSRect))method_getImplementation(m);
  IMP now = imp_implementationWithBlock(^(id v, NSRect r) {
    draws++;
    was(v, @selector(drawRect:), r);
  });
  // The class's own method, or one of its own for what it inherits.
  if (!class_addMethod(NSClassFromString(name), @selector(drawRect:), now, method_getTypeEncoding(m))) method_setImplementation(m, now);
}

static uint64_t cpu_ns(void) {
  struct rusage_info_v4 u;
  if (proc_pid_rusage(getpid(), RUSAGE_INFO_V4, (rusage_info_t *)&u) != 0) return 0;
  static mach_timebase_info_data_t tb;
  if (!tb.denom) mach_timebase_info(&tb);
  return (u.ri_user_time + u.ri_system_time) * tb.numer / tb.denom;
}
static double footprint_mb(void) {
  struct rusage_info_v4 u;
  return proc_pid_rusage(getpid(), RUSAGE_INFO_V4, (rusage_info_t *)&u) == 0 ? u.ri_phys_footprint / 1048576.0 : 0;
}

// Scrolling, a step per display refresh: 40 points down to the end and back, until the time is up.
@interface Scroller : NSObject {
 @public
  double until, last, down;
  long frames, missed;
  uint64_t cpu;
  void (^done)(NSDictionary *);
}
@end
@implementation Scroller
- (void)tick:(CADisplayLink *)l {
  NSScrollView *s = find_table().enclosingScrollView;
  double period = l.targetTimestamp - l.timestamp;
  if (last > 0) missed += MAX(0, lround((l.timestamp - last) / period) - 1);
  last = l.timestamp;
  frames++;
  NSClipView *c = s.contentView;
  double top = -s.contentInsets.top, y = c.bounds.origin.y + down * 40;
  double end = MAX(top, NSHeight(s.documentView.frame) - NSHeight(c.bounds) + s.contentInsets.bottom);
  if (y >= end) {
    y = end;
    down = -1;
  }
  if (y <= top) {
    y = top;
    down = 1;
  }
  [c scrollToPoint:NSMakePoint(c.bounds.origin.x, y)];
  [s reflectScrolledClipView:c];
  if (CACurrentMediaTime() < until) return;
  [l invalidate];
  double ms = (cpu_ns() - cpu) / 1e6;
  done(@{@"frames" : @(frames), @"missed" : @(missed), @"cpu_ms_per_frame" : @(ms / frames), @"footprint_mb" : @(footprint_mb())});
}
@end

static id value_of(id e, SEL s) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Warc-performSelector-leaks"
  return [e respondsToSelector:s] ? [e performSelector:s] : nil;
#pragma clang diagnostic pop
}
static NSArray *ax_rows(void) { return value_of(find_table(), @selector(accessibilityRows)) ?: @[]; }
static NSArray *ax_cells(id row) { return value_of(row, @selector(accessibilityChildren)) ?: @[]; }
static NSString *ax_text(id cell) { return [value_of(cell, @selector(accessibilityValue)) description] ?: @""; }

static NSDictionary *views(void) {
  NSWindow *w = main_window();
  CGFloat h = w.contentView.bounds.size.height;
  NSMutableArray *controls = [NSMutableArray new], *cols = [NSMutableArray new];
  each_view(w.contentView, ^(NSView *v) {
    if (![v isKindOfClass:NSControl.class] || [v isKindOfClass:NSTableView.class] || v.hiddenOrHasHiddenAncestor) return;
    NSRect r = [v convertRect:v.bounds toView:nil];
    NSString *title = [v isKindOfClass:NSButton.class] ? ((NSButton *)v).title : value_of(v, @selector(placeholderString));
    [controls addObject:@{
      @"class" : v.className, @"title" : title ?: @"", @"label" : v.accessibilityLabel ?: @"", @"value" : ((NSControl *)v).stringValue ?: @"", @"enabled" : @(((NSControl *)v).enabled),
      @"x" : @(r.origin.x), @"y" : @(h - NSMaxY(r)), @"w" : @(r.size.width), @"h" : @(r.size.height)
    }];
  });
  NSTableView *t = find_table();
  NSRect head = t.headerView ? [t.headerView convertRect:t.headerView.bounds toView:nil] : NSZeroRect;
  for (NSInteger i = 0; i < t.numberOfColumns; i++) {
    NSRect r = [t convertRect:[t rectOfColumn:i] toView:nil];
    [cols addObject:@{@"title" : t.tableColumns[i].title, @"x" : @(r.origin.x), @"w" : @(r.size.width), @"arrow" : [t indicatorImageInTableColumn:t.tableColumns[i]].name ?: @""}];
  }
  NSRect r0 = t.numberOfRows ? [t convertRect:[t rectOfRow:0] toView:nil] : NSZeroRect;
  return @{
    @"controls" : controls, @"columns" : cols, @"rows" : @(t.numberOfRows), @"selected" : @(t.numberOfSelectedRows), @"header_y" : @(h - NSMidY(head)),
    @"row0_y" : @(h - NSMidY(r0)), @"row_h" : @(t.rowHeight + t.intercellSpacing.height), @"table_h" : @(t.visibleRect.size.height),
    @"focus" : [w.firstResponder className] ?: @"", @"scale" : @(w.backingScaleFactor), @"scroll_y" : @(t.visibleRect.origin.y),
    @"sheet" : @(w.attachedSheet != nil), @"window" : @(w.windowNumber), @"key" : @(w.keyWindow), @"visible" : @(w.visible)
  };
}

static void run(NSString *line, void (^reply)(id)) {  // main thread
  NSArray<NSString *> *a = [line componentsSeparatedByString:@" "];
  NSString *cmd = a[0], *rest = line.length > cmd.length ? [line substringFromIndex:cmd.length + 1] : @"";
  double (^num)(NSUInteger) = ^(NSUInteger i) { return i < a.count ? a[i].doubleValue : 0; };
  NSWindow *w = main_window();
  void (^after)(void) = ^{
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 150 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{ reply(@{@"ok" : @YES}); });
  };
  if ([cmd isEqualToString:@"views"]) {
    reply(views());
  } else if ([cmd isEqualToString:@"click"]) {
    NSPoint p = in_window(num(1), num(2));
    NSEventModifierFlags f = flags_of(a.count > 3 ? a[3] : @"");
    for (NSInteger n = 1; n <= MAX(1, (NSInteger)num(4)); n++) {
      post(mouse(NSEventTypeLeftMouseDown, p, f, n));
      post(mouse(NSEventTypeLeftMouseUp, p, f, n));
    }
    after();
  } else if ([cmd isEqualToString:@"drag"]) {
    NSPoint p = in_window(num(1), num(2)), q = in_window(num(3), num(4));
    post(mouse(NSEventTypeLeftMouseDown, p, 0, 1));
    for (int i = 1; i <= 12; i++) post(mouse(NSEventTypeLeftMouseDragged, NSMakePoint(p.x + (q.x - p.x) * i / 12, p.y + (q.y - p.y) * i / 12), 0, 1));
    post(mouse(NSEventTypeLeftMouseUp, q, 0, 1));
    after();
  } else if ([cmd isEqualToString:@"text"]) {
    [rest enumerateSubstringsInRange:NSMakeRange(0, rest.length)
                             options:NSStringEnumerationByComposedCharacterSequences
                          usingBlock:^(NSString *c, NSRange r, NSRange e, BOOL *stop) { post_key(w.attachedSheet ?: w, c, 0, 0); }];
    after();
  } else if ([cmd isEqualToString:@"enter"]) {
    NSSearchField *top = nil;
    NSMutableArray<NSView *> *all = [NSMutableArray arrayWithObject:w.contentView];
    for (NSUInteger n = 0; n < all.count; n++) {
      NSView *v = all[n];
      [all addObjectsFromArray:v.subviews];
      if (![v isKindOfClass:NSSearchField.class] || v.hiddenOrHasHiddenAncestor) continue;
      // The search field is the one above the filter.
      if (!top || NSMaxY([v convertRect:v.bounds toView:nil]) > NSMaxY([top convertRect:top.bounds toView:nil])) top = (NSSearchField *)v;
    }
    [w makeFirstResponder:top];
    top.stringValue = rest;
    [top sendAction:top.action to:top.target];
    after();
  } else if ([cmd isEqualToString:@"key"]) {
    int k = (int)num(1);
    NSEventModifierFlags f = flags_of(a.count > 2 ? a[2] : @"");
    NSDictionary *chars = @{
      @36 : @"\r", @53 : @"\x1b", @51 : @"\x7f", @48 : @"\t", @8 : @"c", @0 : @"a", @15 : @"r",
      @125 : [NSString stringWithFormat:@"%C", (unichar)NSDownArrowFunctionKey], @126 : [NSString stringWithFormat:@"%C", (unichar)NSUpArrowFunctionKey],
      @121 : [NSString stringWithFormat:@"%C", (unichar)NSPageDownFunctionKey], @119 : [NSString stringWithFormat:@"%C", (unichar)NSEndFunctionKey],
      @123 : [NSString stringWithFormat:@"%C", (unichar)NSLeftArrowFunctionKey], @124 : [NSString stringWithFormat:@"%C", (unichar)NSRightArrowFunctionKey],
      @45 : @"n", @46 : @"m", @3 : @"f", @12 : @"q", @13 : @"w", @17 : @"t", @16 : @"y", @31 : @"o",
      @115 : [NSString stringWithFormat:@"%C", (unichar)NSHomeFunctionKey]
    };
    NSString *s = chars[@(k)] ?: @" ";
    if ([s characterAtIndex:0] >= 0xF700) f |= NSEventModifierFlagFunction | (k >= 123 ? NSEventModifierFlagNumericPad : 0);
    post_key(w, s, (unsigned short)k, f);
    after();
  } else if ([cmd isEqualToString:@"hover"] || [cmd isEqualToString:@"leave"]) {
    // A moved pointer does not come through the event queue for a window that is not in front, so the bar gets it here.
    __block NSView *bar;
    each_view(w.contentView, ^(NSView *v) { if ([v isKindOfClass:NSClassFromString(@"VFBar")]) bar = v; });
    NSEvent *e = mouse(NSEventTypeMouseMoved, in_window(num(1), num(2)), 0, 0);
    if ([cmd isEqualToString:@"leave"]) [bar mouseExited:e];
    else [bar mouseMoved:e];
    reply(@{@"ok" : @(bar != nil)});
  } else if ([cmd isEqualToString:@"bar"]) {
    __block NSView *bar;
    each_view(w.contentView, ^(NSView *v) { if ([v isKindOfClass:NSClassFromString(@"VFBar")]) bar = v; });
    NSMutableDictionary *layers = [NSMutableDictionary new];
    CALayer *root = bar.layer.sublayers.firstObject;
    CGFloat h = bar.bounds.size.height;
    NSMutableArray<CALayer *> *all = [NSMutableArray arrayWithArray:root.sublayers ?: @[]];
    for (NSUInteger n = 0; n < all.count; n++) {
      CALayer *l = all[n];
      [all addObjectsFromArray:l.sublayers ?: @[]];
      if (!l.name) continue;
      CGRect r = [l convertRect:l.bounds toLayer:root];
      NSMutableDictionary *d = [@{@"x" : @(r.origin.x), @"y" : @(h - CGRectGetMaxY(r)), @"w" : @(r.size.width), @"h" : @(r.size.height), @"on" : @(!l.hidden && l.opacity > 0)} mutableCopy];
      if ([l isKindOfClass:CATextLayer.class]) d[@"text"] = [((CATextLayer *)l).string description] && [((CATextLayer *)l).string isKindOfClass:NSAttributedString.class] ? [((CATextLayer *)l).string string] : @"";
      layers[l.name] = d;
    }
    NSMutableArray *ax = [NSMutableArray new];
    for (id<NSAccessibility> p in bar.accessibilityChildren)
      [ax addObject:@{@"role" : p.accessibilityRole ?: @"", @"label" : p.accessibilityLabel ?: @"", @"value" : [p.accessibilityValue description] ?: @"", @"enabled" : @(p.accessibilityEnabled)}];
    __block NSUInteger pieces = 0;
    CAShapeLayer *mask = nil;
    for (CALayer *l in root.sublayers) if ([l.name isEqualToString:@"line"]) mask = (CAShapeLayer *)l.mask;
    if (mask.path) CGPathApplyWithBlock(mask.path, ^(const CGPathElement *e) { if (e->type == kCGPathElementMoveToPoint) pieces++; });
    reply(@{@"there" : @(bar != nil), @"shown" : @(root != nil && root.opacity > 0), @"in_tree" : @(root != nil), @"layers" : layers, @"ax" : ax, @"pieces" : @(pieces), @"first" : w.firstResponder.className ?: @"", @"timers" : @([[bar valueForKey:@"tick"] isValid] + [[bar valueForKey:@"hide"] isValid])});
  } else if ([cmd isEqualToString:@"axstep"]) {
    __block NSView *bar;
    each_view(w.contentView, ^(NSView *v) { if ([v isKindOfClass:NSClassFromString(@"VFBar")]) bar = v; });
    NSArray<id<NSAccessibility>> *p = bar.accessibilityChildren;
    BOOL ok = num(2) > 0 ? [p[(NSUInteger)num(1)] accessibilityPerformIncrement] : num(2) < 0 ? [p[(NSUInteger)num(1)] accessibilityPerformDecrement] : [p[(NSUInteger)num(1)] accessibilityPerformPress];
    reply(@{@"ok" : @(ok)});
  } else if ([cmd isEqualToString:@"down"] || [cmd isEqualToString:@"move"] || [cmd isEqualToString:@"up"]) {
    post(mouse([cmd isEqualToString:@"down"] ? NSEventTypeLeftMouseDown : [cmd isEqualToString:@"up"] ? NSEventTypeLeftMouseUp : NSEventTypeLeftMouseDragged, in_window(num(1), num(2)), 0, 1));
    after();
  } else if ([cmd isEqualToString:@"typed"]) {
    NSString *flags = a.count > 4 ? a[4] : @"";
    NSEventModifierFlags f = flags_of(flags) | ([flags containsString:@"alt"] ? NSEventModifierFlagOption : 0);
    for (NSNumber *t in @[ @(NSEventTypeKeyDown), @(NSEventTypeKeyUp) ])
      post([NSEvent keyEventWithType:t.unsignedIntegerValue location:NSZeroPoint modifierFlags:f timestamp:NSProcessInfo.processInfo.systemUptime
                        windowNumber:w.windowNumber context:nil characters:a[2] charactersIgnoringModifiers:a[3]
                           isARepeat:[flags containsString:@"held"] && t.unsignedIntegerValue == NSEventTypeKeyDown keyCode:(unsigned short)num(1)]);
    reply(@{@"ok" : @YES});
  } else if ([cmd isEqualToString:@"menu"]) {
    NSPoint p = in_window(num(1), num(2));
    last_menu = nil;
    for (NSView *v = [w.contentView.superview hitTest:p]; v && !last_menu; v = v.superview) last_menu = [v menuForEvent:mouse(NSEventTypeRightMouseDown, p, 0, 1)];
    reply(@{@"items" : last_menu ? items_of(last_menu) : @[]});
  } else if ([cmd isEqualToString:@"choose"] || [cmd isEqualToString:@"mainmenu"]) {
    NSMenuItem *i = item_in([cmd isEqualToString:@"choose"] ? last_menu : NSApp.mainMenu, [rest componentsSeparatedByString:@"|"], 0);
    if (!i || !i.enabled) return reply(@{@"error" : i ? @"disabled" : @"no such item"});
    dispatch_async(dispatch_get_main_queue(), ^{ [NSApp sendAction:i.action to:i.target from:i]; });
    after();
  } else if ([cmd isEqualToString:@"barmenu"]) {
    for (NSMenuItem *i in NSApp.mainMenu.itemArray)
      if ([i.submenu.title isEqualToString:rest]) return reply(@{@"items" : items_of(i.submenu)});
    reply(@{@"error" : @"no such menu"});
  } else if ([cmd isEqualToString:@"sheet"]) {
    NSArray<NSString *> *p = [rest componentsSeparatedByString:@"|"];
    __block NSButton *b;
    each_view(w.attachedSheet.contentView, ^(NSView *v) {
      if ([v isKindOfClass:NSButton.class] && [((NSButton *)v).title isEqualToString:p.lastObject]) b = (NSButton *)v;
      else if ([v isKindOfClass:NSTextField.class] && ((NSTextField *)v).editable && p[0].length) ((NSTextField *)v).stringValue = p[0];
    });
    if (!b) return reply(@{@"error" : @"no sheet with that button"});
    [b performClick:nil];
    after();
  } else if ([cmd isEqualToString:@"ax"]) {
    NSMutableArray *out = [NSMutableArray new];
    kept_cells = [NSMutableArray new];
    for (id r in ax_rows()) {
      if (out.count >= 5) break;
      [kept_cells addObjectsFromArray:ax_cells(r)];
      NSMutableArray *cells = [NSMutableArray new];
      for (id c in ax_cells(r))
        [cells addObject:@{
          @"class" : [c className], @"role" : value_of(c, @selector(accessibilityRole)) ?: @"", @"label" : value_of(c, @selector(accessibilityLabel)) ?: @"",
          @"value" : ax_text(c), @"help" : value_of(c, @selector(accessibilityHelp)) ?: @"", @"frame" : NSStringFromRect([c respondsToSelector:@selector(accessibilityFrame)] ? [(id<NSAccessibility>)c accessibilityFrame] : NSZeroRect)
        }];
      [out addObject:@{@"class" : [r className], @"role" : value_of(r, @selector(accessibilityRole)) ?: @"", @"cells" : cells}];
    }
    reply(@{@"table" : find_table().accessibilityRole ?: @"", @"rows" : @(ax_rows().count), @"first" : out});
  } else if ([cmd isEqualToString:@"tip"]) {
    NSTableView *t = find_table();
    NSPoint p = [t convertPoint:in_window(num(1), num(2)) fromView:nil];
    NSInteger r = [t rowAtPoint:p], c = [t columnAtPoint:p];
    NSView *v = r >= 0 ? [t rowViewAtRow:r makeIfNecessary:NO] : nil;
    NSPoint at = [v convertPoint:p fromView:t];
    NSString *text = @"";
    for (NSTrackingArea *a in v.trackingAreas)
      if (c >= 0 && [[a.owner className] containsString:@"ToolTip"] && NSPointInRect(at, a.rect))
        text = [(id<NSViewToolTipOwner>)v view:v stringForToolTip:0 point:at userData:(void *)t.tableColumns[(NSUInteger)c].identifier.integerValue];
    reply(@{@"text" : text ?: @""});
  } else if ([cmd isEqualToString:@"axkept"]) {
    long texts = 0, parents = 0;
    for (id<NSAccessibility> c in kept_cells) {
      if (ax_text(c).length) texts++;
      if ([c accessibilityParent]) parents++;
      (void)[c accessibilityWindow];
      (void)[c accessibilityFrame];
      (void)[c accessibilityRowIndexRange];
      (void)[c accessibilityColumnIndexRange];
      (void)[c accessibilityLabel];
    }
    reply(@{@"cells" : @(kept_cells.count), @"with_text" : @(texts), @"with_row" : @(parents)});
  } else if ([cmd isEqualToString:@"axwalk"]) {
    double before = footprint_mb();
    long rows = 0, cells = 0, texts = 0;
    for (id r in ax_rows()) {
      rows++;
      for (id c in ax_cells(r)) {
        cells++;
        if (ax_text(c).length) texts++;
      }
    }
    reply(@{@"rows" : @(rows), @"cells" : @(cells), @"cells_with_text" : @(texts), @"cost_mb" : @(footprint_mb() - before)});
  } else if ([cmd isEqualToString:@"shot"]) {
    NSView *f = (w.attachedSheet ?: w).contentView.superview;
    NSBitmapImageRep *b = [f bitmapImageRepForCachingDisplayInRect:f.bounds];
    [f cacheDisplayInRect:f.bounds toBitmapImageRep:b];
    reply(@{@"ok" : @([[b representationUsingType:NSBitmapImageFileTypePNG properties:@{}] writeToFile:rest atomically:YES])});
  } else if ([cmd isEqualToString:@"top"]) {
    [find_table() scrollRowToVisible:0];
    after();
  } else if ([cmd isEqualToString:@"windows"]) {
    BOOL was = use_video;
    use_video = NO;
    NSMutableArray *screens = [NSMutableArray new];
    for (NSScreen *s in NSScreen.screens) [screens addObject:@{@"visible" : NSStringFromRect(s.visibleFrame), @"scale" : @(s.backingScaleFactor)}];
    reply(@{@"results" : window_state(main_window()), @"video" : window_state(video_window()), @"screens" : screens, @"active" : @(NSApp.active)});
    use_video = was;
  } else if ([cmd isEqualToString:@"frame"]) {
    [w setFrame:NSMakeRect(num(1), num(2), num(3), num(4)) display:YES];
    after();
  } else if ([cmd isEqualToString:@"behaviour"]) {
    w.collectionBehavior = (NSWindowCollectionBehavior)num(1);
    after();
  } else if ([cmd isEqualToString:@"send"]) {
    [NSApp sendAction:NSSelectorFromString(rest) to:w from:nil];
    after();
  } else if ([cmd isEqualToString:@"reopen"]) {
    [NSApp.delegate applicationShouldHandleReopen:NSApp hasVisibleWindows:w.visible];
    after();
  } else if ([cmd isEqualToString:@"draws"]) {
    static BOOL counting;
    if (!counting) {
      count_draws(@"VFGridRow");
      count_draws(@"VFGridHeader");
      counting = YES;
    }
    reply(@{@"draws" : @(atomic_exchange(&draws, 0))});
  } else if ([cmd isEqualToString:@"use"]) {
    use_video = [rest isEqualToString:@"video"];
    reply(@{@"ok" : @(main_window() != nil)});
  } else if ([cmd isEqualToString:@"picture"]) {
    reply(@{@"width" : @(w.contentView.frame.size.width), @"height" : @(w.contentView.frame.size.height)});
  } else if ([cmd isEqualToString:@"strip"]) {
    NSTitlebarAccessoryViewController *a = w.titlebarAccessoryViewControllers.firstObject;
    __block NSString *text;
    __block NSButton *b;
    NSMutableArray *buttons = [NSMutableArray new];
    if (a && !a.hidden)
      each_view(a.view, ^(NSView *v) {
        if ([v isKindOfClass:NSTextField.class] && !text) text = ((NSTextField *)v).stringValue;
        if ([v isKindOfClass:NSButton.class] && !v.hidden) [buttons addObject:((NSButton *)v).title];
        if ([v isKindOfClass:NSButton.class] && [((NSButton *)v).title isEqualToString:rest]) b = (NSButton *)v;
      });
    if (!rest.length) return reply(@{@"text" : text ?: NSNull.null, @"buttons" : buttons});
    [b performClick:nil];
    reply(@{@"ok" : @(b != nil)});
  } else if ([cmd isEqualToString:@"grab"]) {
    // A process may read its own windows without the screen-recording permission. Not in the SDK any more, still there.
    CGImageRef (*image)(CGRect, uint32_t, uint32_t, uint32_t) = dlsym(RTLD_DEFAULT, "CGWindowListCreateImage");
    CGImageRef i = image ? image(CGRectNull, 1 << 3 /* only this window */, (uint32_t)w.windowNumber, 1 /* no shadow */) : NULL;
    if (!i) return reply(@{@"error" : @"no image"});
    NSBitmapImageRep *b = [[NSBitmapImageRep alloc] initWithCGImage:i];
    CGImageRelease(i);
    // The lowest 100 points as one number, to compare two pictures of a window.
    size_t from = (size_t)MAX(0, b.pixelsHigh - 100 * w.backingScaleFactor) * (size_t)b.bytesPerRow, sum = 1469598103u;
    for (size_t n = from; n < (size_t)b.bytesPerPlane; n++) sum = (sum ^ b.bitmapData[n]) * 1099511628211u;
    reply(@{@"bottom" : [NSString stringWithFormat:@"%zx", sum], @"ok" : @([[b representationUsingType:NSBitmapImageFileTypePNG properties:@{}] writeToFile:rest atomically:YES])});
  } else if ([cmd isEqualToString:@"appearance"]) {
    NSApp.appearance = [NSAppearance appearanceNamed:[rest isEqualToString:@"dark"] ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua];
    after();
  } else if ([cmd isEqualToString:@"scroll"]) {
    Scroller *s = [Scroller new];
    s->down = 1;
    s->cpu = cpu_ns();
    s->until = CACurrentMediaTime() + num(1);
    s->done = ^(NSDictionary *d) { reply(d); };
    [[w displayLinkWithTarget:s selector:@selector(tick:)] addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
  } else if ([cmd isEqualToString:@"resize"]) {
    [w setContentSize:NSMakeSize(num(1), num(2))];
    after();
  } else if ([cmd isEqualToString:@"close"]) {
    [w performClose:nil];
    after();
  } else if ([cmd isEqualToString:@"show"]) {
    [w makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
    after();
  } else {
    reply(@{@"error" : @"unknown command"});
  }
}

static void answer_client(int c) {
  FILE *in = fdopen(dup(c), "r");
  char *line = NULL;
  size_t cap = 0;
  ssize_t n;
  while ((n = getline(&line, &cap, in)) > 0) {
    if (line[n - 1] == '\n') line[n - 1] = 0;
    NSString *l = [NSString stringWithUTF8String:line] ?: @"";
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSData *d;
    dispatch_async(dispatch_get_main_queue(), ^{
      run(l, ^(id v) {
        d = [NSJSONSerialization dataWithJSONObject:v options:0 error:nil];
        dispatch_semaphore_signal(done);
      });
    });
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    write(c, d.bytes, d.length);
    write(c, "\n", 1);
  }
  free(line);
  fclose(in);
  close(c);
}

static void serve(const char *path) {
  int s = socket(AF_UNIX, SOCK_STREAM, 0), c;
  struct sockaddr_un addr = {.sun_family = AF_UNIX};
  strlcpy(addr.sun_path, path, sizeof addr.sun_path);
  unlink(path);
  if (bind(s, (struct sockaddr *)&addr, sizeof addr) != 0 || listen(s, 1) != 0) return;
  while ((c = accept(s, NULL, NULL)) >= 0) answer_client(c);
}

__attribute__((constructor)) static void start(void) {
  const char *path = getenv("DRIVE_SOCKET");
  if (!path) return;
  char *p = strdup(path);
  unsetenv("DYLD_INSERT_LIBRARIES");  // the app's own children run without it
  unsetenv("DRIVE_SOCKET");
  [NSThread detachNewThreadWithBlock:^{ serve(p); }];
}
