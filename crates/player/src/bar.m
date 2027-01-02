// The bar over the bottom of the picture, in the style of YouTube on the web: a line with the played, loaded and remaining
// parts, and under it play/pause, the sound and the time. Core Animation layers in one view of the app's video window,
// drawn here (no picture files). It shows while the pointer moves over the picture and while the video is paused, and
// fades after HIDE_S without movement, together with the pointer. Hidden, its layers are out of the tree, and there is no
// timer and no drawing: what the player says about the position is only noted (docs/player-bar.md).
#import "presenter.h"
#import <QuartzCore/QuartzCore.h>
#include <os/lock.h>
#include <stdatomic.h>

static const CGFloat MARGIN = 12, LINE_Y = 54, REACH = 10;       // the line: from the edges, above the bottom, and how near counts
static const CGFloat THIN = 4, THICK = 6, DOT = 12, BIG_DOT = 16;  // its height and the dot, and the same under the pointer
static const CGFloat BUTTON = 36, BUTTONS_Y = 8, GAP = 2;         // the buttons, and the gap between chapters
static const CGFloat SHADE = 120, VOLUME_W = 56;
static const double HIDE_S = 3, FADE_S = 0.2;

// What the player said last. Any thread writes it; the main thread draws it.
typedef struct {
  double at_s, length_s, from_s, to_s, speed;
  CFTimeInterval since;  // when it was there
  int state;             // 0 no video, 1 playing, 2 paused, 3 over, 4 loading
} now_t;
static os_unfair_lock now_lock = OS_UNFAIR_LOCK_INIT;
static now_t now = {.speed = 1};
static atomic_bool drawn;  // the bar is on the screen

static now_t read_now(void) {
  os_unfair_lock_lock(&now_lock);
  now_t n = now;
  os_unfair_lock_unlock(&now_lock);
  return n;
}
static double position_of(now_t n) {
  double at = n.at_s + (n.state == 1 ? (CACurrentMediaTime() - n.since) * n.speed : 0);
  return n.length_s > 0 ? MIN(MAX(at, 0), n.length_s) : MAX(at, 0);
}

static NSString *clock_text(double s) {
  long t = (long)MAX(0, s + 0.01), h = t / 3600, m = t / 60 % 60;
  return h ? [NSString stringWithFormat:@"%ld:%02ld:%02ld", h, m, t % 60] : [NSString stringWithFormat:@"%ld:%02ld", m, t % 60];
}
// The same for VoiceOver: "1 minute, 5 seconds".
static NSString *spoken(double s) {
  static NSDateComponentsFormatter *f;
  if (!f) {
    f = [NSDateComponentsFormatter new];
    f.unitsStyle = NSDateComponentsFormatterUnitsStyleFull;
    f.allowedUnits = NSCalendarUnitHour | NSCalendarUnitMinute | NSCalendarUnitSecond;
  }
  return [f stringFromTimeInterval:floor(MAX(0, s + 0.01))] ?: @"";
}

@class VFBar;
typedef NS_ENUM(NSInteger, VFPart) { PartNone, PartLine, PartPlay, PartSound, PartVolume, PartOpen };

// One part of the bar for VoiceOver: there also while the bar is hidden.
@interface VFBarPart : NSAccessibilityElement {
 @public
  __weak VFBar *bar;
  VFPart part;
}
@end

@interface VFBar : NSView {
 @public
  CALayer *root, *line, *rest, *loaded, *dot, *play, *sound, *open, *tip, *volume, *volume_on, *volume_knob;
  CAGradientLayer *shade, *played;
  CAShapeLayer *pieces, *play_shape, *sound_shape, *waves, *open_shape;
  CATextLayer *time, *tip_text;
  NSArray<VFBarPart *> *parts;
  NSArray<NSArray *> *chapters;  // [seconds, title] each, in order
  BOOL live, shown, muted, no_sound, inside;
  BOOL has_page;                 // a YouTube video, which a browser can open
  double level;                  // the volume, 0 to 1
  VFPart hover, held;            // under the pointer, and pressed
  double held_s;                 // where the dot is while it is dragged, and until the player is there
  CFTimeInterval held_until, moved_at;
  NSTimer *tick, *hide;
  NSTrackingArea *area;
}
- (void)draw;
- (void)show;
- (void)jumpTo:(double)s;
@end

static __weak VFBar *bar;

static CGPathRef play_path(int state) {  // in BUTTON × BUTTON
  CGMutablePathRef p = CGPathCreateMutable();
  if (state == 1 || state == 4) {
    CGPathAddRoundedRect(p, NULL, CGRectMake(11, 10, 5, 16), 1, 1);
    CGPathAddRoundedRect(p, NULL, CGRectMake(20, 10, 5, 16), 1, 1);
  } else {
    CGPathMoveToPoint(p, NULL, 13, 9.5);
    CGPathAddLineToPoint(p, NULL, 27, 18);
    CGPathAddLineToPoint(p, NULL, 13, 26.5);
    CGPathCloseSubpath(p);
  }
  return (CGPathRef)CFAutorelease(p);
}
static CGPathRef speaker_path(void) {
  CGMutablePathRef p = CGPathCreateMutable();
  const CGPoint at[] = {{9, 15}, {13, 15}, {18, 10}, {18, 26}, {13, 21}, {9, 21}};
  CGPathAddLines(p, NULL, at, 6);
  CGPathCloseSubpath(p);
  return (CGPathRef)CFAutorelease(p);
}
// A frame with an arrow out of it: the video's page, elsewhere.
static CGPathRef open_path(void) {
  CGMutablePathRef p = CGPathCreateMutable();
  const CGPoint frame[] = {{16, 24}, {10.5, 24}, {10.5, 11}, {24, 11}, {24, 17}}, head[] = {{19.5, 26}, {26, 26}, {26, 19.5}};
  CGPathAddLines(p, NULL, frame, 5);
  CGPathAddLines(p, NULL, head, 3);
  CGPathMoveToPoint(p, NULL, 17, 17);
  CGPathAddLineToPoint(p, NULL, 25.5, 25.5);
  return (CGPathRef)CFAutorelease(p);
}
// Beside the speaker: one or two arcs, or a cross without sound.
static CGPathRef waves_path(BOOL off, double level) {
  CGMutablePathRef p = CGPathCreateMutable();
  if (off) {
    CGPathMoveToPoint(p, NULL, 21.5, 15);
    CGPathAddLineToPoint(p, NULL, 27.5, 21);
    CGPathMoveToPoint(p, NULL, 21.5, 21);
    CGPathAddLineToPoint(p, NULL, 27.5, 15);
  } else {
    for (int i = 0; i < (level > 0.5 ? 2 : 1); i++) {
      CGFloat r = 4 + 4 * i;
      CGPathMoveToPoint(p, NULL, 18 + r * cos(-0.9) + 1, 18 + r * sin(-0.9));
      CGPathAddArc(p, NULL, 19, 18, r, -0.9, 0.9, false);
    }
  }
  return (CGPathRef)CFAutorelease(p);
}

@implementation VFBar

- (instancetype)initWithFrame:(NSRect)r {
  self = [super initWithFrame:r];
  level = 1;
  self.wantsLayer = YES;
  CGColorRef white = NSColor.whiteColor.CGColor;
  CALayer * (^add)(CALayer *, CALayer *, NSString *) = ^(CALayer *in, CALayer *l, NSString *name) {
    l.name = name;
    l.delegate = (id<CALayerDelegate>)self;  // no animations of Core Animation's own
    [in addSublayer:l];
    return l;
  };
  root = [CALayer layer];
  root.name = @"bar";
  root.opacity = 0;
  root.autoresizingMask = kCALayerWidthSizable | kCALayerHeightSizable;
  shade = (CAGradientLayer *)add(root, [CAGradientLayer layer], @"shade");
  // Softer than two colours: the dark comes on slowly.
  shade.colors = @[ (id)[NSColor colorWithWhite:0 alpha:0.75].CGColor, (id)[NSColor colorWithWhite:0 alpha:0.4].CGColor, (id)[NSColor colorWithWhite:0 alpha:0.12].CGColor, (id)NSColor.clearColor.CGColor ];
  shade.locations = @[ @0, @0.4, @0.75, @1 ];
  shade.startPoint = CGPointMake(0.5, 0);
  shade.endPoint = CGPointMake(0.5, 1);
  line = add(root, [CALayer layer], @"line");
  pieces = [CAShapeLayer layer];  // the line's rounded ends and the gaps between chapters
  pieces.delegate = (id<CALayerDelegate>)self;
  line.mask = pieces;
  rest = add(line, [CALayer layer], @"rest");
  rest.backgroundColor = [NSColor colorWithWhite:1 alpha:0.2].CGColor;
  loaded = add(line, [CALayer layer], @"loaded");
  loaded.backgroundColor = [NSColor colorWithWhite:1 alpha:0.4].CGColor;
  played = (CAGradientLayer *)add(line, [CAGradientLayer layer], @"played");
  NSColor *red = [NSColor colorWithSRGBRed:1 green:0 blue:0.2 alpha:1];
  played.colors = @[ (id)red.CGColor, (id)red.CGColor, (id)[NSColor colorWithSRGBRed:1 green:0.15 blue:0.5 alpha:1].CGColor ];
  played.locations = @[ @0, @0.8, @1 ];
  played.startPoint = CGPointMake(0, 0.5);
  played.endPoint = CGPointMake(1, 0.5);
  dot = add(root, [CALayer layer], @"dot");
  dot.backgroundColor = red.CGColor;
  dot.opacity = 0;
  play = add(root, [CALayer layer], @"play");
  play_shape = (CAShapeLayer *)add(play, [CAShapeLayer layer], @"play shape");
  play_shape.fillColor = white;
  sound = add(root, [CALayer layer], @"sound");
  sound_shape = (CAShapeLayer *)add(sound, [CAShapeLayer layer], @"speaker");
  sound_shape.fillColor = white;
  sound_shape.path = speaker_path();
  waves = (CAShapeLayer *)add(sound, [CAShapeLayer layer], @"waves");
  waves.fillColor = NULL;
  waves.strokeColor = white;
  waves.lineWidth = 2;
  waves.lineCap = kCALineCapRound;
  open = add(root, [CALayer layer], @"open");
  open_shape = (CAShapeLayer *)add(open, [CAShapeLayer layer], @"open shape");
  open_shape.fillColor = NULL;
  open_shape.strokeColor = white;
  open_shape.lineWidth = 2;
  open_shape.lineCap = kCALineCapRound;
  open_shape.lineJoin = kCALineJoinRound;
  open_shape.path = open_path();
  volume = add(root, [CALayer layer], @"volume");
  CALayer *track = add(volume, [CALayer layer], @"volume line");
  track.frame = CGRectMake(0, BUTTON / 2 - 1.5, VOLUME_W, 3);
  track.cornerRadius = 1.5;
  track.backgroundColor = [NSColor colorWithWhite:1 alpha:0.3].CGColor;
  volume_on = add(volume, [CALayer layer], @"volume on");
  volume_on.cornerRadius = 1.5;
  volume_on.backgroundColor = white;
  volume_knob = add(volume, [CALayer layer], @"volume knob");
  volume_knob.cornerRadius = 6;
  volume_knob.backgroundColor = white;
  for (CALayer *l in @[ play, sound, open ]) l.cornerRadius = BUTTON / 2;
  CATextLayer * (^text)(CALayer *, NSString *) = ^(CALayer *in, NSString *name) {
    CATextLayer *t = (CATextLayer *)add(in, [CATextLayer layer], name);
    t.foregroundColor = white;
    t.truncationMode = kCATruncationEnd;
    return t;
  };
  time = text(root, @"time");
  tip = add(root, [CALayer layer], @"tip");
  tip.backgroundColor = [NSColor colorWithWhite:0.11 alpha:0.9].CGColor;
  tip.cornerRadius = 6;
  tip.opacity = 0;
  tip_text = text(tip, @"tip text");
  tip_text.alignmentMode = kCAAlignmentCenter;
  NSMutableArray *all = [NSMutableArray new];
  for (NSNumber *n in @[ @(PartLine), @(PartPlay), @(PartSound), @(PartVolume), @(PartOpen) ]) {
    VFBarPart *p = [VFBarPart new];
    p->bar = self;
    p->part = n.integerValue;
    [all addObject:p];
  }
  parts = all;
  return self;
}

- (id<CAAction>)actionForLayer:(CALayer *)l forKey:(NSString *)key {
  return (id<CAAction>)NSNull.null;
}
- (BOOL)acceptsFirstMouse:(NSEvent *)e {
  return YES;
}
- (BOOL)mouseDownCanMoveWindow {
  return NO;
}
// Only the line and the buttons are the bar's; above them a click is on the picture.
- (NSView *)hitTest:(NSPoint)p {
  NSPoint at = [self convertPoint:p fromView:self.superview];
  return shown && NSPointInRect(at, self.bounds) && at.y < LINE_Y + REACH ? self : nil;
}

// ---- Places

- (NSRect)lineRect {
  return NSMakeRect(MARGIN, LINE_Y - THICK / 2, MAX(1, self.bounds.size.width - 2 * MARGIN), THICK);
}
- (BOOL)volumeOpen {
  return !no_sound && self.bounds.size.width >= 300 && (hover == PartSound || hover == PartVolume || held == PartVolume);
}
- (BOOL)openFits {
  return has_page && self.bounds.size.width >= 200;
}
- (NSRect)rectOf:(VFPart)p {
  switch (p) {
    case PartOpen: return NSMakeRect(self.bounds.size.width - MARGIN + 6 - BUTTON, BUTTONS_Y, BUTTON, BUTTON);
    case PartLine: return NSInsetRect([self lineRect], 0, -REACH + THICK / 2);
    case PartPlay: return NSMakeRect(MARGIN - 6, BUTTONS_Y, BUTTON, BUTTON);
    case PartSound: return NSMakeRect(MARGIN - 6 + BUTTON + 4, BUTTONS_Y, BUTTON, BUTTON);
    case PartVolume: return NSMakeRect(MARGIN - 6 + 2 * BUTTON + 8, BUTTONS_Y, VOLUME_W, BUTTON);
    default: return NSZeroRect;
  }
}
- (VFPart)partAt:(NSPoint)p {
  if (p.y > LINE_Y - REACH && p.y < LINE_Y + REACH && NSPointInRect(p, self.bounds)) return PartLine;
  for (NSNumber *n in @[ @(PartPlay), @(PartSound) ])
    if (NSPointInRect(p, [self rectOf:n.integerValue])) return n.integerValue;
  if ([self openFits] && NSPointInRect(p, [self rectOf:PartOpen])) return PartOpen;
  if ([self volumeOpen] && NSPointInRect(p, NSInsetRect([self rectOf:PartVolume], -8, 0))) return PartVolume;
  return PartNone;
}
- (double)secondsAt:(CGFloat)x {
  NSRect l = [self lineRect];
  return MIN(MAX((x - l.origin.x) / l.size.width, 0), 1) * read_now().length_s;
}
- (NSArray *)chapterAt:(double)s {
  NSArray *in = nil;
  for (NSArray *c in chapters)
    if ([c[0] doubleValue] <= s + 0.001) in = c;
  return in;
}
- (BOOL)canJump {
  return !live && read_now().length_s > 0;
}
- (double)position {
  if (held == PartLine || CACurrentMediaTime() < held_until) return held_s;
  return position_of(read_now());
}

// ---- Drawing. Everything has its place from here; a layer that is where it was costs nothing.

- (void)place:(CATextLayer *)t text:(NSString *)s size:(CGFloat)size weight:(NSFontWeight)w at:(NSPoint)p max:(CGFloat)max {
  NSFont *f = [NSFont monospacedDigitSystemFontOfSize:size weight:w];
  NSAttributedString *a = [[NSAttributedString alloc] initWithString:s attributes:@{NSFontAttributeName : f, NSForegroundColorAttributeName : NSColor.whiteColor}];
  if (![t.string isEqual:a]) t.string = a;
  t.contentsScale = self.window.backingScaleFactor ?: 2;
  NSSize z = a.size;
  t.frame = CGRectMake(p.x, p.y, MIN(ceil(z.width) + 1, max), ceil(z.height));
}

- (void)draw {
  now_t n = read_now();
  NSRect b = self.bounds;
  double at = [self position], length = n.length_s;
  NSRect l = [self lineRect];
  CGFloat width = l.size.width;
  double part = length > 0 ? MIN(at / length, 1) : 0;
  if (live) part = 1;
  BOOL over = (hover == PartLine || held == PartLine) && [self canJump];
  [CATransaction begin];
  [CATransaction setDisableActions:YES];
  shade.frame = CGRectMake(0, 0, b.size.width, MIN(SHADE, b.size.height));
  line.frame = l;
  CGFloat high = over ? THICK : THIN, low = (THICK - high) / 2;
  // The pieces: one for each chapter.
  CGMutablePathRef path = CGPathCreateMutable();
  NSUInteger count = length > 0 && !live ? chapters.count : 0;
  for (NSUInteger i = 0; i < MAX(count, 1); i++) {
    CGFloat x0 = count && i ? [chapters[i][0] doubleValue] / length * width + GAP / 2 : 0;
    CGFloat x1 = count && i + 1 < count ? [chapters[i + 1][0] doubleValue] / length * width - GAP / 2 : width;
    if (x1 - x0 < 0.5) continue;
    CGFloat r = MIN(high / 2, (x1 - x0) / 2);
    CGPathAddRoundedRect(path, NULL, CGRectMake(x0, low, x1 - x0, high), r, r);
  }
  pieces.frame = line.bounds;
  if (!pieces.path || !CGPathEqualToPath(pieces.path, path)) pieces.path = path;
  CGPathRelease(path);
  rest.frame = line.bounds;
  double from = length > 0 ? n.from_s / length : 0, to = length > 0 ? n.to_s / length : 0;
  loaded.hidden = live || to <= from;
  loaded.frame = CGRectMake(from * width, 0, MAX(0, to - from) * width, THICK);
  played.frame = CGRectMake(0, 0, part * width, THICK);
  CGFloat d = held == PartLine ? BIG_DOT + 2 : over ? BIG_DOT : DOT;
  dot.bounds = CGRectMake(0, 0, d, d);
  dot.cornerRadius = d / 2;
  dot.position = CGPointMake(l.origin.x + part * width, LINE_Y);
  dot.opacity = over ? 1 : 0;
  // The buttons.
  CGColorRef lit = [NSColor colorWithWhite:1 alpha:0.15].CGColor;
  play.frame = [self rectOf:PartPlay];
  play.backgroundColor = hover == PartPlay ? lit : NULL;
  CGPathRef pp = play_path(n.state);
  if (!play_shape.path || !CGPathEqualToPath(play_shape.path, pp)) play_shape.path = pp;
  sound.frame = [self rectOf:PartSound];
  sound.backgroundColor = hover == PartSound && !no_sound ? lit : NULL;
  sound.opacity = no_sound ? 0.4 : 1;
  sound.hidden = b.size.width < 110;
  BOOL off = no_sound || muted || level <= 0;
  CGPathRef wp = waves_path(off, level);
  if (!waves.path || !CGPathEqualToPath(waves.path, wp)) waves.path = wp;
  open.hidden = ![self openFits];
  open.frame = [self rectOf:PartOpen];
  open.backgroundColor = hover == PartOpen ? lit : NULL;
  volume.hidden = ![self volumeOpen];
  volume.frame = [self rectOf:PartVolume];
  CGFloat v = (muted ? 0 : level) * VOLUME_W;
  volume_on.frame = CGRectMake(0, BUTTON / 2 - 1.5, v, 3);
  volume_knob.frame = CGRectMake(v - 6, BUTTON / 2 - 6, 12, 12);
  // The time, as much of it as there is room for.
  CGFloat x = NSMaxX([self rectOf:volume.hidden ? PartSound : PartVolume]) + (volume.hidden ? 6 : 14), room = (open.hidden ? b.size.width - MARGIN : NSMinX(open.frame) - 4) - x;
  NSString *t = live ? @"●  Live" : n.state == 4 || length <= 0 ? (at > 0 ? clock_text(at) : @"") : [NSString stringWithFormat:@"%@ / %@", clock_text(at), clock_text(length)];
  if (!live && room < 8.3 * t.length) t = clock_text(at);
  time.hidden = room < 30;
  [self place:time text:t size:13 weight:NSFontWeightMedium at:NSMakePoint(x, BUTTONS_Y + 10) max:MAX(room, 1)];
  if (live) {
    NSMutableAttributedString *a = [time.string mutableCopy];
    [a addAttribute:NSForegroundColorAttributeName value:[NSColor colorWithCGColor:dot.backgroundColor] range:NSMakeRange(0, 1)];
    time.string = a;
  }
  // The label over the pointer: the chapter and the time there.
  tip.opacity = over || hover == PartOpen ? 1 : 0;
  if (!over && hover == PartOpen) {  // what the button does
    [self place:tip_text text:vf_open_title size:12 weight:NSFontWeightMedium at:NSMakePoint(8, 4) max:MAX(20, width - 16)];
    CGFloat w = tip_text.frame.size.width + 16;
    tip.frame = CGRectMake(MIN(MAX(NSMidX(open.frame) - w / 2, l.origin.x), NSMaxX(l) - w), LINE_Y + 14, w, tip_text.frame.size.height + 8);
  }
  if (over) {
    double s = held == PartLine ? held_s : [self secondsAt:[self pointer].x];
    NSArray *c = [self chapterAt:s];
    NSString *words = c && [c[1] length] ? [NSString stringWithFormat:@"%@  ·  %@", c[1], clock_text(s)] : clock_text(s);
    [self place:tip_text text:words size:12 weight:NSFontWeightMedium at:NSMakePoint(8, 4) max:MAX(20, width - 16)];
    CGFloat w = tip_text.frame.size.width + 16, h = tip_text.frame.size.height + 8;
    CGFloat mid = l.origin.x + (length > 0 ? s / length : 0) * width;
    tip.frame = CGRectMake(MIN(MAX(mid - w / 2, l.origin.x), NSMaxX(l) - w), LINE_Y + 14, w, h);
  }
  [CATransaction commit];
}

- (NSPoint)pointer {
  return last_point;
}
static NSPoint last_point;

// ---- Showing and hiding

- (void)setFrameSize:(NSSize)s {
  [super setFrameSize:s];
  if (shown) [self draw];
}
- (void)viewDidChangeBackingProperties {
  [super viewDidChangeBackingProperties];
  if (shown) [self draw];
}

- (void)fadeTo:(float)o {
  CABasicAnimation *a = [CABasicAnimation animationWithKeyPath:@"opacity"];
  a.fromValue = @(root.presentationLayer ? root.presentationLayer.opacity : root.opacity);
  a.duration = FADE_S;
  root.opacity = o;
  [root addAnimation:a forKey:@"fade"];
}

- (void)show {
  if (read_now().state == 0) return;
  if (!shown) {
    shown = YES;
    atomic_store(&drawn, true);
    if (!root.superlayer) {
      root.frame = self.layer.bounds;
      [self.layer addSublayer:root];
    }
    [self draw];
    [self fadeTo:1];
    vf_bar_shown(YES);
  }
  [self keepTime];
  [self hideLater];
}

- (void)hideNow {
  [hide invalidate];
  hide = nil;
  if (!shown) return;
  shown = NO;
  hover = PartNone;
  atomic_store(&drawn, false);
  [tick invalidate];
  tick = nil;
  [self fadeTo:0];
  vf_bar_shown(NO);
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)((FADE_S + 0.05) * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
    if (!self->shown) [self->root removeFromSuperlayer];  // nothing of it is left to draw
  });
}

// While it is shown and the video plays, four times a second; else there is no timer.
- (void)keepTime {
  BOOL run = shown && read_now().state == 1;
  if (!run) {
    [tick invalidate];
    tick = nil;
  } else if (!tick) {
    __weak VFBar *me = self;
    tick = [NSTimer timerWithTimeInterval:0.25 repeats:YES block:^(NSTimer *t) { [me draw]; }];
    tick.tolerance = 0.05;
    [NSRunLoop.mainRunLoop addTimer:tick forMode:NSRunLoopCommonModes];
  }
}

- (BOOL)stays {
  int s = read_now().state;
  return held != PartNone || s == 2 || s == 3 || (inside && hover != PartNone);
}
- (void)hideLater {
  if (hide || [self stays]) return;
  __weak VFBar *me = self;
  hide = [NSTimer timerWithTimeInterval:HIDE_S repeats:NO block:^(NSTimer *t) { [me hideIfStill]; }];
  hide.tolerance = 0.1;
  [NSRunLoop.mainRunLoop addTimer:hide forMode:NSRunLoopCommonModes];
}
- (void)hideIfStill {
  hide = nil;
  if (!shown || [self stays]) return;
  CFTimeInterval left = HIDE_S - (CACurrentMediaTime() - moved_at);
  if (left > 0.05) {  // it moved meanwhile: one timer, not one for every movement
    __weak VFBar *me = self;
    hide = [NSTimer timerWithTimeInterval:left repeats:NO block:^(NSTimer *t) { [me hideIfStill]; }];
    [NSRunLoop.mainRunLoop addTimer:hide forMode:NSRunLoopCommonModes];
    return;
  }
  if (inside && NSApp.active && self.window.keyWindow) [NSCursor setHiddenUntilMouseMoves:YES];
  [self hideNow];
}

// Something changed: the state, the sound, the chapters. Paused, it comes and stays.
- (void)changed {
  int s = read_now().state;
  if (s == 0) return [self hideNow];
  if (s == 2 || s == 3) [self show];
  if (!shown) return;
  [self draw];
  [self keepTime];
  [self hideLater];
}

// ---- The pointer

- (void)updateTrackingAreas {
  [super updateTrackingAreas];
  if (area) return;  // follows the view by itself
  area = [[NSTrackingArea alloc] initWithRect:NSZeroRect
                                      options:NSTrackingMouseMoved | NSTrackingMouseEnteredAndExited | NSTrackingActiveAlways | NSTrackingInVisibleRect
                                        owner:self
                                     userInfo:nil];
  [self addTrackingArea:area];
}
- (void)pointAt:(NSEvent *)e {
  NSPoint p = [self convertPoint:e.locationInWindow fromView:nil];
  last_point = p;
  inside = NSPointInRect(p, self.bounds);
  moved_at = CACurrentMediaTime();
  hover = inside ? [self partAt:p] : PartNone;
}
- (void)mouseMoved:(NSEvent *)e {
  [self pointAt:e];
  [self show];
  [self draw];
}
- (void)mouseEntered:(NSEvent *)e {
  [self mouseMoved:e];
}
- (void)mouseExited:(NSEvent *)e {
  inside = NO;
  hover = PartNone;
  if (![self stays]) [self hideNow];
  else if (shown) [self draw];
}
- (void)mouseDown:(NSEvent *)e {
  [self pointAt:e];
  held = hover;
  switch (held) {
    case PartLine:
      if (![self canJump]) held = PartNone;
      else held_s = [self secondsAt:last_point.x];
      break;
    case PartPlay: vf_send_command(@"toggle"); break;
    case PartOpen: vf_send_command(@"browser"); break;
    case PartSound:
      if (!no_sound) vf_send_command(off_now(self) ? @"sound:on" : @"set:mute=toggle");
      break;
    case PartVolume: [self volumeAt:last_point.x]; break;
    default: break;
  }
  [self draw];
}
static BOOL off_now(VFBar *b) { return b->muted || b->level <= 0; }
- (void)mouseDragged:(NSEvent *)e {
  VFPart was = held;
  [self pointAt:e];
  if (was == PartLine) held_s = [self secondsAt:last_point.x];
  if (was == PartVolume) [self volumeAt:last_point.x];
  [self draw];
}
- (void)mouseUp:(NSEvent *)e {
  VFPart was = held;
  [self mouseDragged:e];
  held = PartNone;
  if (was == PartLine) [self jumpTo:held_s];  // one seek for the whole drag
  [self draw];
  [self hideLater];
}
- (void)jumpTo:(double)s {
  held_s = s;
  held_until = CACurrentMediaTime() + 5;  // or until the player says it is there (vf_bar_at)
  vf_send_command([NSString stringWithFormat:@"goto:%.3f", s]);
  if (shown) [self draw];
}
- (void)volumeAt:(CGFloat)x {
  double v = MIN(MAX((x - [self rectOf:PartVolume].origin.x) / VOLUME_W, 0), 1);
  v = round(v * 50) / 50;
  if (v == level && !muted) return;
  level = v;
  muted = NO;
  vf_send_command([NSString stringWithFormat:@"volume:%.2f", v]);
}

// ---- VoiceOver

- (BOOL)isAccessibilityElement {
  return NO;
}
- (NSArray *)accessibilityChildren {
  return parts;
}
@end

@implementation VFBarPart
- (id)accessibilityParent {
  return bar;
}
- (NSRect)accessibilityFrame {
  NSRect r = [bar rectOf:part];
  return [bar.window convertRectToScreen:[bar convertRect:r toView:nil]];
}
- (NSAccessibilityRole)accessibilityRole {
  return part == PartLine || part == PartVolume ? NSAccessibilitySliderRole : NSAccessibilityButtonRole;
}
- (NSString *)accessibilityLabel {
  switch (part) {
    case PartLine: return @"Position";
    case PartPlay: {
      int s = read_now().state;
      return s == 1 || s == 4 ? @"Pause" : s == 3 ? @"Play again" : @"Play";
    }
    case PartOpen: return vf_open_title;
    case PartSound: return bar->no_sound ? @"No sound track" : off_now(bar) ? @"Turn the sound on" : @"Mute";
    default: return @"Volume";
  }
}
- (id)accessibilityValue {
  if (part == PartVolume) return [NSString stringWithFormat:@"%.0f %%", (bar->muted ? 0 : bar->level) * 100];
  if (part != PartLine) return nil;
  if (bar->live) return @"Live";
  double at = [bar position], length = read_now().length_s;
  NSArray *c = [bar chapterAt:at];
  NSString *t = length > 0 ? [NSString stringWithFormat:@"%@ of %@", spoken(at), spoken(length)] : spoken(at);
  return [c[1] length] ? [t stringByAppendingFormat:@", %@", c[1]] : t;
}
- (id)accessibilityMinValue {
  return part == PartLine || part == PartVolume ? @0 : nil;
}
- (id)accessibilityMaxValue {
  return part == PartLine ? @(read_now().length_s) : part == PartVolume ? @100 : nil;
}
- (BOOL)isAccessibilityEnabled {
  return read_now().state != 0 && !(part == PartLine && ![bar canJump]) && !((part == PartSound || part == PartVolume) && bar->no_sound) && !(part == PartOpen && !bar->has_page);
}
- (BOOL)step:(int)way {
  if (!self.accessibilityEnabled) return NO;
  if (part == PartLine) vf_send_command(way > 0 ? @"seek:5" : @"seek:-5");
  else if (part == PartVolume) vf_send_command([NSString stringWithFormat:@"volume:%.2f", MIN(MAX((bar->muted ? 0 : bar->level) + way * 0.05, 0), 1)]);
  else return NO;
  return YES;
}
- (BOOL)accessibilityPerformIncrement {
  return [self step:1];
}
- (BOOL)accessibilityPerformDecrement {
  return [self step:-1];
}
- (BOOL)accessibilityPerformPress {
  if (!self.accessibilityEnabled) return NO;
  if (part == PartPlay) vf_send_command(@"toggle");
  else if (part == PartOpen) vf_send_command(@"browser");
  else if (part == PartSound) vf_send_command(off_now(bar) ? @"sound:on" : @"set:mute=toggle");
  else return NO;
  return YES;
}
@end

// ---- From presenter.m (main thread) and from Rust (any thread)

static NSArray *about_chapters;
static BOOL about_live, about_page;

NSView *vf_bar_make(NSRect frame, NSMenu *menu) {
  VFBar *b = [[VFBar alloc] initWithFrame:frame];
  b.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
  b.menu = menu;
  b->chapters = about_chapters;
  b->live = about_live;
  b->has_page = about_page;
  bar = b;
  return b;
}

// The window is closing.
void vf_bar_end(void) {
  [bar hideNow];
  bar = nil;
}

void vf_bar_volume(double level, BOOL muted) {  // main thread
  VFBar *b = bar;
  if (!b || b->held == PartVolume || (b->level == level && b->muted == muted)) return;
  b->level = level;
  b->muted = muted;
  if (b->shown) [b draw];
}
void vf_bar_no_sound(BOOL none) {  // main thread
  VFBar *b = bar;
  if (!b || b->no_sound == none) return;
  b->no_sound = none;
  if (b->shown) [b draw];
}

// Where the video is and what is loaded, about once a second. Nothing is drawn for it while the bar is hidden.
void vf_bar_at(double at_s, double length_s, double from_s, double to_s) {
  os_unfair_lock_lock(&now_lock);
  now.at_s = at_s;
  now.since = CACurrentMediaTime();
  now.length_s = length_s;
  now.from_s = from_s;
  now.to_s = to_s;
  os_unfair_lock_unlock(&now_lock);
  if (!atomic_load(&drawn)) return;
  dispatch_async(dispatch_get_main_queue(), ^{
    VFBar *b = bar;
    if (!b) return;
    if (fabs(at_s - b->held_s) < 6) b->held_until = 0;  // the player is where the dot was put
    if (b->shown) [b draw];
  });
}

// The state (as in `now`) and the speed.
void vf_bar_state(int state, double speed) {
  os_unfair_lock_lock(&now_lock);
  CFTimeInterval t = CACurrentMediaTime();
  if (now.state == 1) now.at_s += (t - now.since) * now.speed;  // as far as it played
  now.since = t;
  now.state = state;
  now.speed = speed > 0 ? speed : 1;
  os_unfair_lock_unlock(&now_lock);
  dispatch_async(dispatch_get_main_queue(), ^{ [bar changed]; });
}

// A new video: JSON {"live": bool, "length_s": n, "chapters": [[seconds, title], ...], "id": its YouTube id}.
void vf_bar_about(const char *json) {
  NSData *d = json ? [NSData dataWithBytes:json length:strlen(json)] : nil;
  NSDictionary *v = d ? [NSJSONSerialization JSONObjectWithData:d options:0 error:nil] : nil;
  if (![v isKindOfClass:NSDictionary.class]) return;
  double length = [v[@"length_s"] isKindOfClass:NSNumber.class] ? [v[@"length_s"] doubleValue] : 0;
  os_unfair_lock_lock(&now_lock);
  now.length_s = length;
  now.from_s = now.to_s = 0;
  os_unfair_lock_unlock(&now_lock);
  dispatch_async(dispatch_get_main_queue(), ^{
    about_chapters = [v[@"chapters"] isKindOfClass:NSArray.class] ? v[@"chapters"] : nil;
    about_live = [v[@"live"] boolValue];
    about_page = [v[@"id"] isKindOfClass:NSString.class] && [v[@"id"] length] > 0;
    VFBar *b = bar;
    if (!b) return;
    b->chapters = about_chapters;
    b->live = about_live;
    b->has_page = about_page;
    b->held_until = 0;
    if (b->shown) [b draw];
  });
}
