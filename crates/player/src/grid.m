// The table control (grid.h).
#import "grid.h"
#import "presenter.h"
#import <CoreText/CoreText.h>

static const CGFloat PAD = 4, ROW_H = 24;
enum { MAX_SHOWN = 500, CELL_BYTES = 1700 };  // 400 characters of up to 4 bytes (tableview.rs DRAWN)

// ---- Drawing a cell

enum { INK_TEXT, INK_DIM, INK_SELECTED, INKS };

static NSFont *cell_font(void) {
  static NSFont *f;
  if (!f) f = [NSFont systemFontOfSize:NSFont.systemFontSize];
  return f;
}

static NSDictionary *ink(int i) {
  static NSDictionary *a[INKS];
  if (!a[i]) {
    NSColor *c = i == INK_SELECTED ? NSColor.whiteColor : [NSColor colorWithWhite:i == INK_DIM ? 0.5 : 0.9 alpha:1];
    a[i] = @{(id)kCTFontAttributeName : cell_font(), (id)kCTForegroundColorAttributeName : (id)c.CGColor};
  }
  return a[i];
}

// One line, cut with an ellipsis, centred in the cell's height; the view is flipped.
static void draw_cell(CGContextRef ctx, NSString *s, NSRect cell, NSDictionary *attrs, BOOL right) {
  CGFloat w = cell.size.width - 2 * PAD;
  if (!s.length || w <= 0) return;
  CFAttributedStringRef as = CFAttributedStringCreate(NULL, (__bridge CFStringRef)s, (__bridge CFDictionaryRef)attrs);
  CTLineRef line = CTLineCreateWithAttributedString(as);
  CFRelease(as);
  double width = CTLineGetTypographicBounds(line, NULL, NULL, NULL);
  if (width > w) {
    CFAttributedStringRef d = CFAttributedStringCreate(NULL, CFSTR("\u2026"), (__bridge CFDictionaryRef)attrs);
    CTLineRef dots = CTLineCreateWithAttributedString(d);
    CTLineRef cut = CTLineCreateTruncatedLine(line, w, kCTLineTruncationEnd, dots);
    CFRelease(d);
    CFRelease(dots);
    CFRelease(line);
    if (!cut) return;  // not even the ellipsis fits
    line = cut;
    width = w;
  }
  NSFont *f = cell_font();
  CGContextSetTextMatrix(ctx, CGAffineTransformMakeScale(1, -1));
  CGContextSetTextPosition(ctx, right ? NSMaxX(cell) - PAD - width : cell.origin.x + PAD, cell.origin.y + (cell.size.height + f.ascender + f.descender) / 2);
  CTLineDraw(line, ctx);
  CFRelease(line);
}

// The mark of the video that is playing: a triangle at the cell's left, in the text's colour.
static const CGFloat MARK_W = 14;
static void draw_mark(CGContextRef ctx, NSRect cell, NSDictionary *attrs) {
  CGFloat x = cell.origin.x + PAD, y = NSMidY(cell);
  CGContextSetFillColorWithColor(ctx, (__bridge CGColorRef)attrs[(id)kCTForegroundColorAttributeName]);
  CGContextMoveToPoint(ctx, x, y - 5);
  CGContextAddLineToPoint(ctx, x + 8.5, y);
  CGContextAddLineToPoint(ctx, x, y + 5);
  CGContextFillPath(ctx);
}

// ---- The row view: draws its cells

@interface VFGrid ()
@property(readonly) int64_t playing;  // the index of the row whose video is in the video window, or -1
- (int)textOf:(uint32_t)row field:(NSInteger)field into:(char *)buf;
- (BOOL)isRight:(NSInteger)field;
- (NSString *)noteOf:(uint32_t)row field:(NSInteger)field;  // nil when the cell has none
- (uint64_t)noted;  // the columns whose cells can have one, a bit per field
@end

@interface VFGridRow : NSTableRowView {
 @public
  uint32_t row;  // index in the list
  __weak VFGrid *grid;
}
@end

@implementation VFGridRow
- (BOOL)isFlipped { return YES; }
// A tooltip area over each cell that can say more; the text is read when the pointer rests there.
- (void)placeTips {
  [self removeAllToolTips];
  NSTableView *t = grid.table;
  uint64_t noted = [grid noted];
  NSInteger i = 0;
  for (NSTableColumn *c in noted ? t.tableColumns : @[]) {
    NSRect r = [t rectOfColumn:i++];
    NSInteger f = c.identifier.integerValue;
    if (f >= 0 && (noted >> f & 1)) [self addToolTipRect:NSMakeRect(r.origin.x, 0, r.size.width, t.rowHeight) owner:self userData:(void *)f];
  }
}
- (NSString *)view:(NSView *)v stringForToolTip:(NSToolTipTag)tag point:(NSPoint)p userData:(void *)field {
  return [grid noteOf:row field:(NSInteger)field] ?: @"";
}
- (void)drawRect:(NSRect)dirty {
  [super drawRect:dirty];  // the selection
  NSTableView *t = (NSTableView *)self.superview;
  VFGrid *g = grid;
  if (!g || ![t isKindOfClass:NSTableView.class]) return;
  CGContextRef ctx = NSGraphicsContext.currentContext.CGContext;
  char buf[CELL_BYTES];
  NSInteger i = 0;
  for (NSTableColumn *c in t.tableColumns) {
    BOOL mark = i == 0 && g.playing == row;  // in the first column, whichever that is
    NSRect r = [t rectOfColumn:i++];
    r.origin.y = 0;
    r.size.height = self.bounds.size.height;
    if (!NSIntersectsRect(r, dirty)) continue;
    NSInteger f = c.identifier.integerValue;
    int state = [g textOf:row field:f into:buf];
    BOOL marked = self.selected && self.emphasized;
    if (mark) {
      draw_mark(ctx, r, ink(marked ? INK_SELECTED : INK_TEXT));
      r.origin.x += MARK_W;
      r.size.width -= MARK_W;
    }
    if (state == 0) draw_cell(ctx, [NSString stringWithUTF8String:buf], r, ink(marked ? INK_SELECTED : INK_TEXT), [g isRight:f]);
    else if (state > 0) draw_cell(ctx, state == 1 ? @"\u2026" : state == 2 ? @"?" : @"\u2014", r, ink(marked ? INK_SELECTED : INK_DIM), [g isRight:f]);
  }
}
@end

// ---- Accessibility: AppKit gives a table without cell views rows whose cells have no text, so the table gives its own:
// one light element per row and per cell, made only when a client (VoiceOver) asks, with no view behind them. The text
// is read when asked for.

@class VFAXRow;
@interface VFGridTable : NSTableView {
 @public
  NSMutableDictionary<NSNumber *, VFAXRow *> *axRows;  // by the row's index in the list, so a sort keeps them
}
@property(weak) VFGrid *grid;
- (VFAXRow *)axRow:(NSInteger)r;
@end
@interface VFGrid ()
- (NSInteger)positionOf:(uint32_t)row;
- (uint32_t)rowAt:(NSInteger)r;
- (void)openRow:(NSInteger)r;
@end

@interface VFAXCell : NSAccessibilityElement {
 @public
  __weak VFAXRow *owner;
  NSTableColumn *column;
}
@end
@interface VFAXRow : NSAccessibilityElement {
 @public
  __weak VFGridTable *table;
  uint32_t row;
  NSArray<VFAXCell *> *cells;
}
- (NSRect)frameIn:(NSTableColumn *)c;
- (NSString *)textIn:(NSTableColumn *)c;
- (NSString *)noteIn:(NSTableColumn *)c;
@end

// A client may hold a cell after its list is gone, so everything here goes through messages, which a missing row
// answers with nothing.
@implementation VFAXCell
- (NSAccessibilityRole)accessibilityRole { return NSAccessibilityCellRole; }
- (id)accessibilityParent { return owner; }
- (id)accessibilityWindow { return [owner accessibilityWindow]; }
- (id)accessibilityTopLevelUIElement { return [owner accessibilityWindow]; }
- (NSString *)accessibilityLabel { return column.title; }
- (id)accessibilityValue { return [owner textIn:column] ?: @""; }
- (NSString *)accessibilityHelp { return [owner noteIn:column]; }
- (NSArray *)accessibilityChildren { return @[]; }
- (NSRange)accessibilityRowIndexRange { return NSMakeRange((NSUInteger)MAX(0, [owner accessibilityIndex]), 1); }
- (NSRange)accessibilityColumnIndexRange {
  NSUInteger i = [column.tableView.tableColumns indexOfObject:column];
  return NSMakeRange(column.tableView && i != NSNotFound ? i : 0, 1);
}
- (NSRect)accessibilityFrame { return owner && column.tableView ? [owner frameIn:column] : NSZeroRect; }
- (BOOL)isAccessibilityElement { return YES; }
@end

@implementation VFAXRow
- (NSAccessibilityRole)accessibilityRole { return NSAccessibilityRowRole; }
- (NSAccessibilitySubrole)accessibilitySubrole { return NSAccessibilityTableRowSubrole; }
- (id)accessibilityParent { return table; }
- (id)accessibilityWindow { return table.window; }
- (id)accessibilityTopLevelUIElement { return table.window; }
- (NSInteger)accessibilityIndex { return [table.grid positionOf:row]; }
- (NSArray *)accessibilityChildren {
  NSArray<NSTableColumn *> *cols = table.tableColumns;
  BOOL same = cells.count == cols.count;
  for (NSUInteger i = 0; same && i < cols.count; i++) same = cells[i]->column == cols[i];
  if (!same) {
    NSMutableArray *a = [NSMutableArray arrayWithCapacity:cols.count];
    for (NSTableColumn *c in cols) {
      VFAXCell *e = [VFAXCell new];
      e->owner = self;
      e->column = c;
      [a addObject:e];
    }
    cells = a;
  }
  return cells;
}
- (NSArray *)accessibilityVisibleChildren { return self.accessibilityChildren; }
- (NSRect)frameIn:(NSTableColumn *)c {
  VFGridTable *t = table;
  NSInteger r = [t.grid positionOf:row];
  if (!t.window || r < 0) return NSZeroRect;
  NSRect f = [t rectOfRow:r];
  if (c) f = NSIntersectionRect(f, [t rectOfColumn:(NSInteger)[t.tableColumns indexOfObject:c]]);
  return [t.window convertRectToScreen:[t convertRect:f toView:nil]];
}
// The playing row says so in its first cell, where its mark is.
- (NSString *)textIn:(NSTableColumn *)c {
  NSString *t = [self plainTextIn:c];
  return table.grid.playing == row && c == table.tableColumns.firstObject ? [@"playing, " stringByAppendingString:t] : t;
}
- (NSString *)plainTextIn:(NSTableColumn *)c {
  VFGrid *g = table.grid;
  if (!g) return @"";
  char buf[CELL_BYTES];
  switch ([g textOf:row field:c.identifier.integerValue into:buf]) {
    case 1: return @"loading";
    case 2: return @"not known";
    case 3: return @"not available";
    default: return [NSString stringWithUTF8String:buf] ?: @"";
  }
}
- (NSString *)noteIn:(NSTableColumn *)c { return [table.grid noteOf:row field:c.identifier.integerValue]; }
- (NSRect)accessibilityFrame { return [self frameIn:nil]; }
- (BOOL)isAccessibilitySelected {
  NSInteger r = [table.grid positionOf:row];
  return r >= 0 && [table isRowSelected:r];
}
- (void)setAccessibilitySelected:(BOOL)on {
  NSInteger r = [table.grid positionOf:row];
  if (r < 0) return;
  if (on) {
    [table selectRowIndexes:[NSIndexSet indexSetWithIndex:(NSUInteger)r] byExtendingSelection:NO];
    [table scrollRowToVisible:r];
  } else {
    [table deselectRow:r];
  }
}
- (BOOL)accessibilityPerformPress {  // opens the row, as a double-click does
  NSInteger r = [table.grid positionOf:row];
  if (r >= 0) [table.grid openRow:r];
  return r >= 0;
}
- (BOOL)isAccessibilityElement { return YES; }
@end

// ---- The table

@interface VFGrid () <NSTableViewDataSource, NSTableViewDelegate, NSMenuDelegate>
- (void)copyRows;
@end

// The header: its menu is for the column under the click.
@interface VFGridHeader : NSTableHeaderView {
 @public
  NSInteger menuColumn;
}
@end
@implementation VFGridHeader
- (NSMenu *)menuForEvent:(NSEvent *)e {
  menuColumn = [self columnAtPoint:[self convertPoint:e.locationInWindow fromView:nil]];
  return [super menuForEvent:e];
}
@end

@implementation VFGridTable
- (void)keyDown:(NSEvent *)e {
  if ((e.keyCode == 36 || e.keyCode == 76) && self.selectedRow >= 0) [self.grid openRow:self.selectedRow];  // Return
  else [super keyDown:e];
}
- (void)copy:(id)sender { [self.grid copyRows]; }
- (BOOL)validateUserInterfaceItem:(id<NSValidatedUserInterfaceItem>)i {
  if (i.action == @selector(copy:)) return self.numberOfSelectedRows > 0;
  return [super validateUserInterfaceItem:i];
}
- (VFAXRow *)axRow:(NSInteger)r {
  if (r < 0 || r >= self.numberOfRows) return nil;
  if (!axRows) axRows = [NSMutableDictionary new];
  NSNumber *key = @([self.grid rowAt:r]);
  VFAXRow *e = axRows[key];
  if (!e) {
    e = [VFAXRow new];
    e->table = self;
    e->row = key.unsignedIntValue;
    axRows[key] = e;
  }
  return e;
}
- (NSArray *)axRows:(NSIndexSet *)which {
  NSMutableArray *a = [NSMutableArray arrayWithCapacity:which.count];
  [which enumerateIndexesUsingBlock:^(NSUInteger r, BOOL *stop) {
    VFAXRow *e = [self axRow:(NSInteger)r];
    if (e) [a addObject:e];
  }];
  return a;
}
- (NSArray *)accessibilityRows { return [self axRows:[NSIndexSet indexSetWithIndexesInRange:NSMakeRange(0, (NSUInteger)self.numberOfRows)]]; }
- (NSArray *)accessibilityVisibleRows { return [self axRows:[NSIndexSet indexSetWithIndexesInRange:[self rowsInRect:self.visibleRect]]]; }
- (NSArray *)accessibilitySelectedRows { return [self axRows:self.selectedRowIndexes]; }
- (NSInteger)accessibilityRowCount { return self.numberOfRows; }
- (NSInteger)accessibilityColumnCount { return self.numberOfColumns; }
- (NSArray *)accessibilityChildren {
  id head = self.headerView;
  return head ? [self.accessibilityRows arrayByAddingObject:head] : self.accessibilityRows;
}
- (NSArray *)accessibilityVisibleChildren { return self.accessibilityVisibleRows; }
- (id)accessibilityCellForColumn:(NSInteger)c row:(NSInteger)r {
  NSArray *cells = [self axRow:r].accessibilityChildren;
  return c >= 0 && c < (NSInteger)cells.count ? cells[(NSUInteger)c] : nil;
}
- (id)accessibilityHitTest:(NSPoint)p {
  NSPoint at = [self convertPoint:[self.window convertPointFromScreen:p] fromView:nil];
  return [self accessibilityCellForColumn:[self columnAtPoint:at] row:[self rowAtPoint:at]] ?: [super accessibilityHitTest:p];
}
@end

@implementation VFGrid {
  const vf_source *src;
  uint32_t order[MAX_SHOWN];
  uint64_t generation;
  BOOL applying;    // a change made here, not by the user: not reported back
  VFGridHeader *header;
  uint64_t rightFields, noteFields;
  int seenFirst, seenLast;
}

- (instancetype)initWithSource:(const vf_source *)source {
  if (!(self = [super init])) return nil;
  src = source;
  VFGridTable *t = [VFGridTable new];
  t.grid = self;
  _table = t;
  header = [[VFGridHeader alloc] initWithFrame:t.headerView.frame];
  t.headerView = header;
  t.style = NSTableViewStylePlain;
  t.rowHeight = ROW_H;
  t.intercellSpacing = NSZeroSize;
  t.backgroundColor = NSColor.blackColor;
  t.columnAutoresizingStyle = NSTableViewNoColumnAutoresizing;
  t.allowsMultipleSelection = YES;
  t.allowsColumnSelection = NO;
  t.allowsTypeSelect = NO;
  t.dataSource = self;
  t.delegate = self;
  t.target = self;
  t.doubleAction = @selector(rowPicked:);
  NSMenu *hm = [NSMenu new];
  hm.delegate = self;
  header.menu = hm;
  NSMenu *rm = [NSMenu new];
  rm.autoenablesItems = NO;
  rm.delegate = self;
  t.menu = rm;
  _scroll = [NSScrollView new];
  _scroll.documentView = t;
  _scroll.hasVerticalScroller = YES;
  _scroll.hasHorizontalScroller = YES;
  _scroll.autohidesScrollers = YES;
  _scroll.backgroundColor = NSColor.blackColor;
  _scroll.contentView.postsBoundsChangedNotifications = YES;
  [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(scrolled:) name:NSViewBoundsDidChangeNotification object:_scroll.contentView];
  return self;
}
- (void)dealloc { [NSNotificationCenter.defaultCenter removeObserver:self]; }

- (NSDictionary *)answer:(char *)json {
  if (!json) return @{};
  NSData *d = [NSData dataWithBytes:json length:strlen(json)];
  src->free(json);
  NSDictionary *v = [NSJSONSerialization JSONObjectWithData:d options:0 error:nil];
  return [v isKindOfClass:NSDictionary.class] ? v : @{};
}
- (NSDictionary *)act:(NSDictionary *)what {
  NSData *d = [NSJSONSerialization dataWithJSONObject:what options:0 error:nil];
  if (!d) return @{};
  NSString *s = [[NSString alloc] initWithData:d encoding:NSUTF8StringEncoding];
  return [self answer:src->act(s.UTF8String)];
}
- (uint32_t)rowAt:(NSInteger)r { return order[r]; }
- (NSInteger)positionOf:(uint32_t)row {
  for (NSInteger r = 0; r < _count; r++)
    if (order[r] == row) return r;
  return -1;
}
- (int)textOf:(uint32_t)row field:(NSInteger)field into:(char *)buf { return src->cell(generation, row, (int)field, buf, CELL_BYTES); }
- (BOOL)isRight:(NSInteger)f { return f >= 0 && (rightFields >> f & 1); }
- (uint64_t)noted { return noteFields; }
- (NSString *)noteOf:(uint32_t)row field:(NSInteger)f {
  char buf[CELL_BYTES];
  if (f < 0 || !(noteFields >> f & 1) || [self textOf:row field:VF_FIELD_NOTE + f into:buf] != 0 || !buf[0]) return nil;
  return [NSString stringWithUTF8String:buf];
}

// ---- Reading the table again

- (void)sync:(NSDictionary *)state {
  applying = YES;
  uint64_t old = generation;
  _count = src->rows(order, MAX_SHOWN, &generation);
  _playing = [state[@"playing"] isKindOfClass:NSNumber.class] ? [state[@"playing"] longLongValue] : -1;
  [self applyColumns:state];
  [_table noteNumberOfRowsChanged];
  // The row views on screen stay and show the row that is there now: cheaper than reloading the table.
  [_table enumerateAvailableRowViewsUsingBlock:^(NSTableRowView *v, NSInteger r) {
    if (r >= 0 && r < self->_count) [self give:(VFGridRow *)v row:r];
  }];
  NSSet *selected = [NSSet setWithArray:state[@"selected"] ?: @[]];
  NSMutableIndexSet *at = [NSMutableIndexSet new];
  for (NSInteger r = 0; selected.count && r < _count; r++)
    if ([selected containsObject:@(order[r])]) [at addIndex:(NSUInteger)r];
  if (![at isEqualToIndexSet:_table.selectedRowIndexes]) [_table selectRowIndexes:at byExtendingSelection:NO];
  if (generation != old) {
    if (_count && ![state[@"shrunk"] boolValue]) [_table scrollRowToVisible:0];
    seenFirst = -1;  // tell the new list what is on screen
  }
  VFGridTable *t = (VFGridTable *)_table;
  if (t->axRows) {  // someone reads the table through accessibility
    if (generation != old) [t->axRows removeAllObjects];
    NSAccessibilityPostNotification(t, NSAccessibilityLayoutChangedNotification);
  }
  applying = NO;
  [self tellVisible];
}

- (void)give:(VFGridRow *)v row:(NSInteger)r {
  v->row = order[r];
  v->grid = self;
  [v placeTips];
  v.needsDisplay = YES;
}

- (void)applyColumns:(NSDictionary *)state {
  _table.accessibilityLabel = state[@"list_title"];
  NSArray<NSDictionary *> *want = state[@"columns"];
  NSMutableSet *ids = [NSMutableSet new];
  for (NSDictionary *w in want) [ids addObject:[w[@"f"] stringValue]];
  for (NSTableColumn *c in _table.tableColumns.copy)
    if (![ids containsObject:c.identifier]) [_table removeTableColumn:c];
  NSArray<NSDictionary *> *sort = state[@"sort"];
  static NSString *const small[] = {@"\u00b9", @"\u00b2", @"\u00b3", @"\u2074", @"\u2075", @"\u2076", @"\u2077", @"\u2078", @"\u2079"};
  NSInteger i = 0;
  for (NSDictionary *w in want) {
    NSString *ident = [w[@"f"] stringValue];
    NSTableColumn *c = [_table tableColumnWithIdentifier:ident];
    if (!c) {
      c = [[NSTableColumn alloc] initWithIdentifier:ident];
      c.minWidth = 24;
      c.maxWidth = 2000;
      c.resizingMask = NSTableColumnUserResizingMask;
      c.headerToolTip = w[@"about"];
      if ([w[@"right"] boolValue]) {
        rightFields |= 1ull << ident.integerValue;
        c.headerCell.alignment = NSTextAlignmentRight;
      }
      if ([w[@"note"] boolValue]) noteFields |= 1ull << ident.integerValue;
      [_table addTableColumn:c];
    }
    NSInteger at = [_table columnWithIdentifier:ident];
    if (at != i) [_table moveColumn:at toColumn:i];
    if (fabs(c.width - [w[@"width"] doubleValue]) > 0.5) c.width = [w[@"width"] doubleValue];
    // The sort's place among several keys, after the title; the arrow says which way.
    NSString *title = w[@"title"];
    NSImage *arrow = nil;
    for (NSUInteger k = 0; k < sort.count; k++) {
      if (![sort[k][@"f"] isEqual:w[@"f"]]) continue;
      arrow = [NSImage imageNamed:[sort[k][@"descending"] boolValue] ? @"NSDescendingSortIndicator" : @"NSAscendingSortIndicator"];
      if (sort.count > 1 && k < 9) title = [title stringByAppendingString:small[k]];
    }
    if (![c.title isEqualToString:title]) c.title = title;
    if ([_table indicatorImageInTableColumn:c] != arrow) [_table setIndicatorImage:arrow inTableColumn:c];
    i++;
  }
  header.needsDisplay = YES;
}

- (void)redraw {
  [_table enumerateAvailableRowViewsUsingBlock:^(NSTableRowView *v, NSInteger r) {
    v.needsDisplay = YES;
  }];
}

- (void)redrawRow:(uint32_t)row fields:(uint64_t)fields generation:(uint64_t)g {
  if (g != generation) return;
  [_table enumerateAvailableRowViewsUsingBlock:^(NSTableRowView *v, NSInteger r) {
    if (((VFGridRow *)v)->row != row) return;
    NSInteger i = 0;
    for (NSTableColumn *c in self->_table.tableColumns) {
      NSRect cell = [self->_table rectOfColumn:i++];
      if (fields >> c.identifier.integerValue & 1) [v setNeedsDisplayInRect:NSMakeRect(cell.origin.x, 0, cell.size.width, v.bounds.size.height)];
    }
  }];
}

- (NSArray<NSDictionary *> *)columns {
  NSMutableArray *a = [NSMutableArray new];
  for (NSTableColumn *c in _table.tableColumns) [a addObject:@{@"field" : @(c.identifier.integerValue), @"width" : @(lround(c.width))}];
  return a;
}

- (CGFloat)below { return NSHeight(_table.bounds) - NSMaxY(_table.visibleRect); }

// The rows on screen, so their details are fetched first.
- (void)tellVisible {
  NSRange r = [_table rowsInRect:_table.visibleRect];
  int first = (int)r.location, last = (int)NSMaxRange(r) - 1;
  if (!r.length || (first == seenFirst && last == seenLast)) return;
  seenFirst = first;
  seenLast = last;
  src->visible(first, last);
}
- (void)scrolled:(NSNotification *)n {
  if (applying) return;
  [self tellVisible];
  [self.owner gridScrolled:self];
}

// ---- What the user does

- (void)openRow:(NSInteger)r {
  if (r < 0 || r >= _count) return;
  char buf[CELL_BYTES];
  if ([self textOf:order[r] field:VF_FIELD_ID into:buf] == 0 && buf[0]) [self.owner grid:self open:[NSString stringWithUTF8String:buf]];
}
- (void)rowPicked:(id)sender { [self openRow:_table.clickedRow]; }  // -1 on a header
- (void)playClicked:(id)sender { [self openRow:_table.clickedRow]; }
- (void)sendItem:(NSMenuItem *)i { [self.owner grid:self send:i.representedObject]; }
// The menu of the row under the click.
- (void)fillRowMenu:(NSMenu *)m {
  [m removeAllItems];
  NSInteger r = _table.clickedRow;
  NSDictionary *d = r >= 0 && r < _count ? [self act:@{@"do" : @"row", @"row" : @(order[r])}] : @{};
  NSMenuItem * (^add)(NSString *, SEL, NSString *) = ^(NSString *title, SEL action, NSString *command) {
    NSMenuItem *i = [m addItemWithTitle:title action:action keyEquivalent:@""];
    i.target = self;
    i.representedObject = command;
    i.enabled = d[@"id"] != nil;
    return i;
  };
  NSString *from = [d[@"from"] isKindOfClass:NSString.class] ? d[@"from"] : nil;
  add(from ? [@"Play from " stringByAppendingString:from] : @"Play", @selector(playClicked:), nil);
  if (from) add(@"Play from the Beginning", @selector(sendItem:), [@"begin:" stringByAppendingString:d[@"id"]]);
  add(vf_open_title, @selector(sendItem:), [@"browser:" stringByAppendingString:d[@"id"] ?: @""]);
  [m addItem:NSMenuItem.separatorItem];
  add(@"Copy", @selector(copyClicked:), nil);
  NSArray<NSString *> *watched = d[@"watched"];
  if (!watched.count) return;
  NSString *title = watched.count == 1 ? @"Remove from Watched" : [NSString stringWithFormat:@"Remove %lu from Watched", (unsigned long)watched.count];
  add(title, @selector(sendItem:), [@"forget:" stringByAppendingString:[watched componentsJoinedByString:@","]]);
}
- (void)copyClicked:(id)sender {
  NSInteger r = _table.clickedRow;
  if (r >= 0 && ![_table isRowSelected:r]) [_table selectRowIndexes:[NSIndexSet indexSetWithIndex:(NSUInteger)r] byExtendingSelection:NO];
  [self copyRows];
}
- (void)copyRows {
  NSString *text = [self act:@{@"do" : @"copy"}][@"text"];
  if (!text.length || !_table.numberOfSelectedRows) return;
  NSPasteboard *p = NSPasteboard.generalPasteboard;
  [p clearContents];
  [p setString:text forType:NSPasteboardTypeString];
  [p setString:text forType:NSPasteboardTypeTabularText];
}

// ---- NSTableView's delegate and data source

- (NSInteger)numberOfRowsInTableView:(NSTableView *)t { return _count; }
- (NSView *)tableView:(NSTableView *)t viewForTableColumn:(NSTableColumn *)c row:(NSInteger)r { return nil; }
- (NSTableRowView *)tableView:(NSTableView *)t rowViewForRow:(NSInteger)r {
  VFGridRow *v = [t makeViewWithIdentifier:@"row" owner:nil];
  if (!v) {
    v = [VFGridRow new];
    v.identifier = @"row";
  }
  if (r < _count) [self give:v row:r];
  return v;
}
- (void)tableView:(NSTableView *)t didClickTableColumn:(NSTableColumn *)c {
  NSEventModifierFlags m = NSApp.currentEvent.modifierFlags;
  [self.owner grid:self clicked:c.identifier.integerValue add:(m & (NSEventModifierFlagShift | NSEventModifierFlagCommand)) != 0];
}
- (void)tableViewColumnDidMove:(NSNotification *)n { [self columnsChanged]; }
- (void)tableViewColumnDidResize:(NSNotification *)n { [self columnsChanged]; }
- (void)columnsChanged {
  [_table enumerateAvailableRowViewsUsingBlock:^(NSTableRowView *v, NSInteger r) {
    [(VFGridRow *)v placeTips];
    v.needsDisplay = YES;
  }];
  if (!applying) [self.owner gridColumnsChanged:self];
}
- (void)tableViewSelectionDidChange:(NSNotification *)n {
  if (applying) return;
  NSMutableArray *a = [NSMutableArray new];
  [_table.selectedRowIndexes enumerateIndexesUsingBlock:^(NSUInteger r, BOOL *stop) {
    if ((NSInteger)r < self->_count) [a addObject:@(self->order[r])];
  }];
  [self act:@{@"do" : @"select", @"rows" : a}];
}
- (void)menuNeedsUpdate:(NSMenu *)m {
  if (m == _table.menu) {
    [self fillRowMenu:m];
    return;
  }
  [m removeAllItems];
  NSInteger c = header->menuColumn;
  [self.owner grid:self fillMenu:m forColumn:c >= 0 && c < _table.numberOfColumns ? _table.tableColumns[(NSUInteger)c].identifier.integerValue : -1];
}
@end
