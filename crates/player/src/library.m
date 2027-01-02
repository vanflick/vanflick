// The app's own window: the YouTube search field, the filter bar, the table (grid.m) and the line under it. The player
// process never builds it. What it shows comes from the table (tableview.rs, read here on the main thread) and from the
// app's status (app.rs `window_status`), sent when something changed: there is no timer here.
//
// A search, the new videos, the history and Watch Later are the same table; each comes back with its own columns, sort
// and filter. Only a search has the button that sends YouTube its limits.
#import "grid.h"
#import "presenter.h"

static NSSearchField *search;
static const vf_source *source;

@interface VFLibrary : NSView <VFGridOwner, NSSearchFieldDelegate, NSMenuDelegate, NSUserInterfaceValidations>
@end
static VFLibrary *lib;

static NSTextField *small_label(void) {
  NSTextField *l = [NSTextField labelWithString:@""];
  l.font = [NSFont systemFontOfSize:NSFont.smallSystemFontSize];
  l.textColor = [NSColor colorWithWhite:0.65 alpha:1];
  l.lineBreakMode = NSLineBreakByTruncatingTail;
  return l;
}

@implementation VFLibrary {
 @public
  VFGrid *grid;
  NSSearchField *filter;
  NSButton *views, *limits;               // beside the filter bar
  NSTextField *info;                      // under it: a filter error at its place, or what a search or a button said
  NSTextField *kept;                      // above it: a filter from before hides rows, with a button that clears it
  NSButton *clear;                        // (both made when first needed)
  NSTextField *footer;                    // under the table
  NSButton *resort, *more20, *more100, *again;  // each made when first needed (0.3 MB while hidden)
  NSMutableDictionary *status;            // app.rs `window_status`
  NSString *list;                         // the kind listed ("search", "feed", "history", "watch_later")
  BOOL arranged, asked;                   // asked: the next page was asked for and no status has answered yet
  NSString *applied;                      // the filter in use, as the table has it
  NSString *typed;                        // the filter bar's text when it was last applied (or did not parse)
  NSString *busy, *note, *error;          // for `info`, the most urgent first: error, busy, note, then the limits
  NSUInteger errorAt;
}

- (NSButton *)button:(NSString *)title action:(SEL)action tip:(NSString *)tip {
  NSButton *b = [NSButton buttonWithTitle:title target:self action:action];
  b.controlSize = NSControlSizeSmall;
  b.font = [NSFont systemFontOfSize:[NSFont systemFontSizeForControlSize:NSControlSizeSmall]];
  b.toolTip = tip;
  [self addSubview:b];
  return b;
}

- (NSButton *)button:(NSButton *)b show:(BOOL)show title:(NSString *)title action:(SEL)action tip:(NSString *)tip {
  if (show && !b) b = [self button:title action:action tip:tip];
  b.hidden = !show;
  if (show && ![b.title isEqualToString:title]) b.title = title;
  return b;
}

- (instancetype)initWithFrame:(NSRect)f {
  if (!(self = [super initWithFrame:f])) return nil;
  self.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
  status = [NSMutableDictionary new];
  applied = typed = @"";
  search = [NSSearchField new];
  search.placeholderString = @"Search YouTube, or paste a video\u2019s link";
  search.sendsWholeSearchString = YES;
  search.target = self;
  search.action = @selector(searchEntered:);
  [self addSubview:search];

  filter = [NSSearchField new];
  filter.delegate = self;
  filter.target = self;
  filter.action = @selector(filterTyped:);  // its clear button
  filter.sendsSearchStringImmediately = YES;
  ((NSSearchFieldCell *)filter.cell).searchButtonCell.accessibilityElement = NO;
  [self addSubview:filter];
  views = [self button:@"Views \u25be" action:@selector(popViews:) tip:@"Saved views: the columns, the sort and the filter under a name"];
  limits = [self button:@"Search YouTube with These Limits"
                 action:@selector(searchWithLimits:)
                    tip:@"Search again, sending YouTube the parts of the filter and the sort it understands. The line below says which; the rest stays on this Mac."];
  info = small_label();
  [self addSubview:info];

  grid = [[VFGrid alloc] initWithSource:source];
  grid.owner = self;
  [self addSubview:grid.scroll];

  footer = small_label();
  [self addSubview:footer];
  search.nextKeyView = filter;
  filter.nextKeyView = grid.table;
  grid.table.nextKeyView = search;
  return self;
}
- (BOOL)isFlipped { return YES; }

// Frames set by hand: a handful of views in rows, with no constraints to solve or keep.
- (void)layout {
  [super layout];
  CGFloat w = self.bounds.size.width, h = self.bounds.size.height, x = 12, y = 12;
  search.frame = NSMakeRect(x, y, w - 2 * x, 24);
  y += 24 + 8;
  limits.hidden = ![self isSearch];
  {
    CGFloat lw = limits.hidden ? 0 : NSWidth([self fit:limits]) + 6, vw = NSWidth([self fit:views]);
    CGFloat fw = MAX(140, w - 2 * x - lw - vw - 6);
    filter.frame = NSMakeRect(x, y, fw, 24);
    views.frame = NSMakeRect(x + fw + 6, y, vw, 24);
    limits.frame = NSMakeRect(x + fw + 6 + vw + 6, y, lw, 24);
    y += 24 + 6;
  }
  if (kept && !kept.hidden) {
    CGFloat bw = NSWidth([self fit:clear]), tw = MIN(ceil([kept.cell cellSize].width) + 4, w - 2 * x - bw - 8);
    kept.frame = NSMakeRect(x, y, tw, 16);
    clear.frame = NSMakeRect(x + tw + 8, y - 3, bw, 22);
    y += 24;
  }
  if (!info.hidden) {
    CGFloat at = error ? MIN(MAX(x, [self errorX]), MAX(x, w - 260)) : x;
    info.frame = NSMakeRect(at, y - 3, w - at - x, 16);
    y += 16;
  }
  CGFloat bottom = 0;
  NSMutableArray<NSButton *> *right = [NSMutableArray new];
  if (more100) [right addObject:more100];
  if (more20) [right addObject:more20];
  if (again) [right addObject:again];
  if (resort) [right addObject:resort];
  BOOL any = footer.stringValue.length > 0;
  for (NSButton *b in right) any = any || !b.hidden;
  footer.hidden = !any;
  if (any) {
    bottom = 28;
    CGFloat r = w - 10;
    for (NSButton *b in right) {
      if (b.hidden) continue;
      CGFloat bw = NSWidth([self fit:b]);
      r -= bw;
      b.frame = NSMakeRect(r, h - 25, bw, 22);
      r -= 6;
    }
    footer.frame = NSMakeRect(x, h - 21, MAX(0, r - x), 16);
  }
  grid.scroll.frame = NSMakeRect(0, y, w, MAX(0, h - y - bottom));
}
- (NSRect)fit:(NSButton *)b {
  NSSize s = b.intrinsicContentSize;
  return NSMakeRect(0, 0, ceil(s.width), ceil(s.height));
}

// ---- The line under the filter bar

- (CGFloat)errorX {  // where the character the filter stopped at is drawn
  NSText *e = filter.currentEditor;
  if ([e isKindOfClass:NSTextView.class] && filter.window) {
    NSRect r = [(NSTextView *)e firstRectForCharacterRange:NSMakeRange(MIN(errorAt, e.string.length), 0) actualRange:NULL];
    if (r.origin.x > 0) return [self convertPoint:[filter.window convertPointFromScreen:r.origin] fromView:nil].x - 4;
  }
  NSString *before = [filter.stringValue substringToIndex:MIN(errorAt, filter.stringValue.length)];
  return NSMinX(filter.frame) + 22 + [before sizeWithAttributes:@{NSFontAttributeName : filter.font}].width;
}

- (void)showInfo {
  NSString *t = error ? [@"\u25b2 " stringByAppendingString:error] : busy ?: note ?: status[@"youtube_limits"];
  if (![t isKindOfClass:NSString.class]) t = @"";
  info.textColor = error ? [NSColor colorWithRed:1 green:0.45 blue:0.4 alpha:1] : [NSColor colorWithWhite:0.75 alpha:1];
  info.stringValue = info.toolTip = t;
  info.hidden = !t.length;
  [self markError];
  self.needsLayout = YES;
}

// Rows that a filter from before hides never look missing: said under the filter bar, with one click to show them.
- (void)showKept {
  NSString *t = status[@"filter_notice"];
  BOOL on = [t isKindOfClass:NSString.class] && t.length;
  if (on && !kept) {
    kept = small_label();
    kept.textColor = [NSColor colorWithRed:1 green:0.8 blue:0.35 alpha:1];
    [self addSubview:kept];
  }
  if (on && ![kept.stringValue isEqualToString:t]) kept.stringValue = kept.toolTip = t;
  kept.hidden = !on;
  clear = [self button:clear show:on title:@"Clear Filter" action:@selector(clearFilter:) tip:@"Show every loaded result"];
}

// The filter's text from the wrong place on is red while it is wrong.
- (void)markError {
  NSText *e = filter.currentEditor;
  if (![e isKindOfClass:NSTextView.class]) return;
  NSTextStorage *s = ((NSTextView *)e).textStorage;
  NSRange all = NSMakeRange(0, s.length);
  if (!all.length) return;
  [s addAttribute:NSForegroundColorAttributeName value:NSColor.controlTextColor range:all];
  NSUInteger at = MIN(errorAt, s.length - 1);
  if (error) [s addAttribute:NSForegroundColorAttributeName value:[NSColor colorWithRed:1 green:0.45 blue:0.4 alpha:1] range:NSMakeRange(at, s.length - at)];
}

// ---- The line under the table

- (void)showStatus {
  NSMutableArray *parts = [NSMutableArray new];
  for (NSString *k in @[ @"summary", @"named", @"missing", @"details", @"paging" ]) {
    NSString *t = status[k];
    if (asked && [k isEqualToString:@"paging"]) t = @"Loading more\u2026";
    if ([t isKindOfClass:NSString.class] && t.length) [parts addObject:t];
  }
  footer.stringValue = footer.toolTip = [parts componentsJoinedByString:@" \u00b7 "];
  NSInteger n = [status[@"out_of_order"] integerValue];
  resort = [self button:resort show:n > 0 title:[NSString stringWithFormat:@"%ld %@ out of order \u00b7 Re-sort", (long)n, n == 1 ? @"row" : @"rows"]
                 action:@selector(resortNow:)
                    tip:@"Put the rows in order again: rows never move by themselves"];
  again = [self button:again show:[status[@"details_stopped"] boolValue] title:@"Fetch Details Again" action:@selector(startDetails:)
                   tip:@"The fetching of details stopped; start it again"];
  // In YouTube's order scrolling loads the next page; otherwise, or after a page that failed, these do.
  BOOL loading = asked || [status[@"loading"] boolValue];
  BOOL offer = [status[@"more"] boolValue] && ![self loadsByScrolling];
  more20 = [self button:more20 show:offer title:@"Load 20 More" action:@selector(load20:) tip:@"New rows go at the end; Re-sort puts them in their place"];
  more100 = [self button:more100 show:offer title:@"Load up to 100 More" action:@selector(load100:) tip:@"Up to five more pages of YouTube's results"];
  more20.enabled = more100.enabled = !loading;
  [self showKept];
  self.needsLayout = YES;
}
- (BOOL)isSearch { return !list || [list isEqualToString:@"search"]; }
- (BOOL)loadsByScrolling { return [status[@"loads_by_scrolling"] boolValue] && !arranged; }

// When the end of the list is within `rows` rows of the view and scrolling loads more: ask for the next page, once.
// Scrolling asks five rows ahead; a list that arrives is checked with 0, so a page is loaded without scrolling only
// when the window shows the whole list.
- (void)checkEnd:(int)rows {
  if (asked || [status[@"loading"] boolValue] || ![self loadsByScrolling] || !grid.count || !self.window.visible) return;
  if ([grid below] > rows * grid.table.rowHeight + 1) return;
  asked = YES;
  [self showStatus];
  vf_send_event(VF_EV_MORE, (double)grid.count);
}

// ---- What the table and the app say

- (void)sync:(NSDictionary *)state {
  if (!state) state = [grid act:@{@"do" : @"state"}][@"state"];
  [grid sync:state];
  arranged = [state[@"arranged"] boolValue];
  NSString *now = state[@"filter"] ?: @"";
  if (![list isEqualToString:state[@"list"]]) {  // another kind of list, with its own filter: nothing typed for the last one stays
    list = state[@"list"];
    filter.stringValue = typed = applied = now;
    error = nil;
    NSString *what = [self isSearch] ? @"Filter the loaded results" : @"Filter the loaded videos";
    filter.placeholderString = [what stringByAppendingString:@": length>20m published:7days views>10k !live"];
    filter.accessibilityLabel = what;
  }
  // The filter changed elsewhere (the command line, a saved view, a header's menu): say it in the bar. While someone
  // types, the bar keeps their text: only a change that did not come from it replaces it.
  if (![now isEqualToString:applied]) {
    applied = now;
    if (![[filter.stringValue stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet] isEqualToString:now]) {
      filter.stringValue = typed = now;
      error = nil;
    }
  }
  [self showInfo];
  [self showStatus];
  if (grid.count) vf_app_message_hide();
}

- (void)took:(NSDictionary *)answer {  // the table's answer to something done here
  NSDictionary *e = answer[@"error"];
  if (e) {
    error = e[@"message"];
    errorAt = [e[@"at"] unsignedIntegerValue];
    [self showInfo];
    return;
  }
  error = nil;
  note = answer[@"message"];
  if (answer[@"status"]) [status addEntriesFromDictionary:answer[@"status"]];
  if (answer[@"state"]) [self sync:answer[@"state"]];
}

- (void)setStatus:(NSDictionary *)s {
  asked = NO;
  [status setDictionary:s];
  [self showInfo];
  [self showStatus];
  dispatch_async(dispatch_get_main_queue(), ^{ [self checkEnd:0]; });  // a tall window may already show the end
}

// ---- What the user does

- (void)searchEntered:(NSSearchField *)s {
  if (s.stringValue.length) vf_send_event(VF_EV_SEARCH, 0);
}
- (void)filterTyped:(id)sender {
  NSString *t = filter.stringValue;
  if ([t isEqualToString:typed]) return;
  typed = t.copy;
  NSDictionary *a = [grid act:@{@"do" : @"filter", @"text" : t, @"list" : list ?: @""}];
  if (a[@"state"]) applied = a[@"state"][@"filter"];  // the bar has it already, spaces and all
  [self took:a];
  [self toTop];
}
- (void)clearFilter:(id)sender {
  filter.stringValue = @"";
  [self filterTyped:filter];
}
- (void)resetLayout:(id)sender {
  filter.stringValue = typed = applied = @"";  // also a text that does not parse
  [self took:[grid act:@{@"do" : @"reset"}]];
  [self toTop];
}
// After a sort or a filter the answer is at the top of the list.
- (void)toTop {
  if (grid.count) [grid.table scrollRowToVisible:0];
}
- (void)controlTextDidChange:(NSNotification *)n {
  if (n.object == filter) [self filterTyped:filter];
}
- (BOOL)control:(NSControl *)c textView:(NSTextView *)t doCommandBySelector:(SEL)s {
  // Return and the down arrow go from the filter to the rows.
  if (c != filter || (s != @selector(moveDown:) && s != @selector(insertNewline:))) return NO;
  if (!grid.count) return NO;
  [self.window makeFirstResponder:grid.table];
  if (grid.table.selectedRow < 0) [grid.table selectRowIndexes:[NSIndexSet indexSetWithIndex:0] byExtendingSelection:NO];
  return YES;
}
- (void)searchWithLimits:(id)sender {
  note = nil;
  vf_send_command(@"limits");
}
- (void)load:(NSString *)command {
  asked = YES;
  [self showStatus];
  vf_send_command(command);
}
- (void)load20:(id)sender { [self load:@"more:20"]; }
- (void)load100:(id)sender { [self load:@"more:100"]; }
- (void)resortNow:(id)sender { [self took:[grid act:@{@"do" : @"resort"}]]; }
- (void)startDetails:(id)sender { vf_send_command(@"details:start"); }

- (void)grid:(VFGrid *)g open:(NSString *)videoId { vf_send_command([@"pick:" stringByAppendingString:videoId]); }
- (void)grid:(VFGrid *)g send:(NSString *)command { vf_send_command(command); }
- (void)grid:(VFGrid *)g clicked:(NSInteger)f add:(BOOL)add {
  [self took:[grid act:@{@"do" : @"click", @"f" : @(f), @"add" : @(add)}]];
  [self toTop];
}
- (void)gridColumnsChanged:(VFGrid *)g { [grid act:@{@"do" : @"columns", @"columns" : [grid columns], @"list" : list ?: @""}]; }
- (void)gridScrolled:(VFGrid *)g { [self checkEnd:5]; }

// ---- Menus

- (NSMenuItem *)item:(NSString *)title action:(SEL)action with:(id)what in:(NSMenu *)m {
  NSMenuItem *i = [m addItemWithTitle:title action:action keyEquivalent:@""];
  i.target = self;
  i.representedObject = what;
  return i;
}

// A header's menu: sort by it, filter by it (each item writes a term into the filter bar), hide it, choose columns.
- (void)grid:(VFGrid *)g fillMenu:(NSMenu *)m forColumn:(NSInteger)f {
  if (f >= 0) {
    NSDictionary *info_ = [grid act:@{@"do" : @"menu", @"f" : @(f)}];
    NSString *name = info_[@"name"] ?: @"";
    NSString *title = [[grid.table tableColumnWithIdentifier:@(f).stringValue].title copy] ?: @"";
    [self item:@"Sort Ascending" action:@selector(sortBy:) with:@[ @(f), @NO ] in:m];
    [self item:@"Sort Descending" action:@selector(sortBy:) with:@[ @(f), @YES ] in:m];
    NSMenuItem *none = [self item:[list isEqualToString:@"watched"] ? @"Last Watched First" : @"YouTube's Order" action:@selector(sortNone:) with:nil in:m];
    none.hidden = !arranged;
    [m addItem:NSMenuItem.separatorItem];
    for (NSDictionary *t in info_[@"terms"]) {
      NSMenuItem *i = [self item:t[@"title"] action:@selector(writeTerm:) with:@[ @(f), t[@"term"] ] in:m];
      i.toolTip = t[@"term"];
    }
    [self item:[NSString stringWithFormat:@"Type a Filter: %@:\u2026", name] action:@selector(typeTerm:) with:name in:m];
    if ([info_[@"filtered"] boolValue]) [self item:@"Remove This Column's Filter" action:@selector(writeTerm:) with:@[ @(f) ] in:m];
    [m addItem:NSMenuItem.separatorItem];
    [self item:[NSString stringWithFormat:@"Hide \u201c%@\u201d", title] action:@selector(toggleColumn:) with:@(f) in:m];
  }
  NSMenuItem *c = [m addItemWithTitle:@"Columns" action:nil keyEquivalent:@""];
  c.submenu = [self menuNamed:@"Columns"];
}
- (NSMenu *)menuNamed:(NSString *)t {
  NSMenu *m = [[NSMenu alloc] initWithTitle:t];
  m.delegate = self;
  return m;
}
- (void)menuNeedsUpdate:(NSMenu *)m {
  [m removeAllItems];
  if ([m.title isEqualToString:@"Columns"]) {
    for (NSDictionary *f in [grid act:@{@"do" : @"fields"}][@"fields"])
      [self item:f[@"title"] action:@selector(toggleColumn:) with:f[@"f"] in:m].state = [f[@"shown"] boolValue] ? NSControlStateValueOn : NSControlStateValueOff;
    [m addItem:NSMenuItem.separatorItem];
    [self item:@"Default Columns" action:@selector(defaultColumns:) with:nil in:m];
    return;
  }
  NSArray<NSDictionary *> *saved = [grid act:@{@"do" : @"views"}][@"views"];
  NSMenu *del = [[NSMenu alloc] initWithTitle:@"Delete"];
  for (NSDictionary *v in saved) {
    [self item:v[@"name"] action:@selector(loadView:) with:v[@"name"] in:m];
    if ([v[@"own"] boolValue]) [self item:v[@"name"] action:@selector(deleteView:) with:v[@"name"] in:del];
  }
  if (saved.count) [m addItem:NSMenuItem.separatorItem];
  [self item:@"Save This View\u2026" action:@selector(saveView:) with:nil in:m];
  if (del.numberOfItems) [m addItemWithTitle:@"Delete" action:nil keyEquivalent:@""].submenu = del;
}
- (BOOL)validateUserInterfaceItem:(id<NSValidatedUserInterfaceItem>)i {
  SEL a = i.action;
  if (a == @selector(resortNow:)) return resort && !resort.hidden;
  if (a == @selector(load20:) || a == @selector(load100:)) return [status[@"more"] boolValue] && !asked && ![status[@"loading"] boolValue];
  // The last column stays.
  if (a == @selector(toggleColumn:) && grid.table.numberOfColumns == 1 && [[grid columns][0][@"field"] isEqual:((NSMenuItem *)i).representedObject]) return NO;
  if (a == @selector(searchWithLimits:)) return [self isSearch];
  return YES;
}
- (BOOL)validateMenuItem:(NSMenuItem *)i {
  if (i.action == @selector(toggleRemember:)) i.state = [[grid act:@{@"do" : @"remembers"}][@"on"] boolValue] ? NSControlStateValueOn : NSControlStateValueOff;
  return [self validateUserInterfaceItem:i];
}

- (void)sortBy:(NSMenuItem *)i {
  NSArray *w = i.representedObject;
  [self sortKeys:@[ @{@"field" : [self nameOf:[w[0] integerValue]], @"descending" : w[1]} ]];
}
- (void)sortNone:(id)sender { [self sortKeys:@[]]; }
- (void)sortKeys:(NSArray *)keys {
  [self took:[grid act:@{@"do" : @"sort", @"keys" : keys}]];
  [self toTop];
}
- (NSString *)nameOf:(NSInteger)f {
  for (NSDictionary *d in [grid act:@{@"do" : @"fields"}][@"fields"])
    if ([d[@"f"] integerValue] == f) return d[@"name"];
  return @"";
}
- (void)writeTerm:(NSMenuItem *)i {
  NSArray *w = i.representedObject;
  NSMutableDictionary *d = [@{@"do" : @"term", @"f" : w[0], @"text" : filter.stringValue} mutableCopy];
  if (w.count > 1) d[@"term"] = w[1];
  NSDictionary *a = [grid act:d];
  NSString *t = a[@"state"][@"filter"];
  if (t) filter.stringValue = typed = applied = t;
  [self took:a];
}
- (void)typeTerm:(NSMenuItem *)i {
  NSString *t = filter.stringValue;
  if (t.length && ![t hasSuffix:@" "]) t = [t stringByAppendingString:@" "];
  filter.stringValue = [NSString stringWithFormat:@"%@%@:", t, i.representedObject];
  [self.window makeFirstResponder:filter];
  filter.currentEditor.selectedRange = NSMakeRange(filter.stringValue.length, 0);
}
- (void)toggleColumn:(NSMenuItem *)i {
  NSMutableArray *c = [[grid columns] mutableCopy];
  NSUInteger at = [c indexOfObjectPassingTest:^BOOL(NSDictionary *d, NSUInteger n, BOOL *stop) { return [d[@"field"] isEqual:i.representedObject]; }];
  if (at == NSNotFound) [c addObject:@{@"field" : i.representedObject}];
  else if (c.count > 1) [c removeObjectAtIndex:at];  // the last column stays: an empty list means the default columns
  [self took:[grid act:@{@"do" : @"columns", @"columns" : c}]];
  if (at == NSNotFound) [grid.table scrollColumnToVisible:grid.table.numberOfColumns - 1];
}
- (void)defaultColumns:(id)sender { [self took:[grid act:@{@"do" : @"columns", @"columns" : @[]}]]; }

- (void)popViews:(NSButton *)b { [[self menuNamed:@"Views"] popUpMenuPositioningItem:nil atLocation:NSMakePoint(0, b.bounds.size.height + 4) inView:b]; }
- (void)loadView:(NSMenuItem *)i {
  note = nil;
  vf_send_command([@"view:load:" stringByAppendingString:i.representedObject]);
}
- (void)deleteView:(NSMenuItem *)i {
  NSAlert *a = [NSAlert new];
  a.messageText = [NSString stringWithFormat:@"Delete the view \u201c%@\u201d?", i.representedObject];
  a.informativeText = @"The table stays as it is.";
  [a addButtonWithTitle:@"Delete"];
  [a addButtonWithTitle:@"Cancel"];
  [a beginSheetModalForWindow:self.window completionHandler:^(NSModalResponse r) {
    if (r == NSAlertFirstButtonReturn) vf_send_command([@"view:delete:" stringByAppendingString:i.representedObject]);
  }];
}
- (void)saveView:(id)sender {
  NSAlert *a = [NSAlert new];
  a.messageText = @"Save this view";
  a.informativeText = @"The columns with their widths, the sort and the filter, under a name. A saved view of the same name is replaced.";
  NSTextField *name = [[NSTextField alloc] initWithFrame:NSMakeRect(0, 0, 240, 24)];
  name.placeholderString = @"Name";
  a.accessoryView = name;
  a.window.initialFirstResponder = name;
  [a addButtonWithTitle:@"Save"];
  [a addButtonWithTitle:@"Cancel"];
  [a beginSheetModalForWindow:self.window completionHandler:^(NSModalResponse r) {
    NSString *n = [name.stringValue stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet];
    if (r == NSAlertFirstButtonReturn && n.length) vf_send_command([@"view:save:" stringByAppendingString:n]);
  }];
}

- (void)focus:(NSView *)v {
  [self.window makeKeyAndOrderFront:nil];
  [NSApp activateIgnoringOtherApps:YES];
  [self.window makeFirstResponder:v];
}
- (void)focusFilter:(id)sender { [self focus:filter]; }
- (void)showHistory:(id)sender { vf_send_event(VF_EV_HISTORY, 0); }
- (void)showWatchLater:(id)sender { vf_send_event(VF_EV_WATCH_LATER, 0); }
- (void)showFeed:(id)sender { vf_send_event(VF_EV_FEED, 0); }
- (void)showWatched:(id)sender { vf_send_command(@"watched"); }
- (void)toggleRemember:(id)sender { vf_send_command(@"set:remember_watched=toggle"); }
- (void)clearWatched:(id)sender {
  vf_window_show(NULL);
  NSAlert *a = [NSAlert new];
  a.messageText = @"Clear the watched list?";
  a.informativeText = @"It is deleted from this Mac and cannot be brought back. Every video then starts at its beginning.";
  [a addButtonWithTitle:@"Clear List"];
  [a addButtonWithTitle:@"Cancel"];
  [a beginSheetModalForWindow:self.window completionHandler:^(NSModalResponse r) {
    if (r == NSAlertFirstButtonReturn) vf_send_command(@"watched:clear");
  }];
}
@end

// ---- For Rust (ffi.rs)

void vf_table_source(const vf_source *s) { source = s; }

int vf_library_enabled(void) { return lib != nil; }

static void add_item(NSMenu *m, NSInteger at, NSString *title, SEL action, NSString *key, NSEventModifierFlags mods) {
  NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:title action:action keyEquivalent:key];
  i.target = lib;
  if (key.length) i.keyEquivalentModifierMask = mods;
  [m insertItem:i atIndex:at];
}

// Build the search field, the filter bar and the table into the window (the app process only, once, before the window
// is shown), with their menu items.
void vf_library_enable(void) {
  vf_on_main_sync(^{
    if (lib) return;
    NSWindow *win = vf_app_window();
    NSView *content = vf_app_content();
    win.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    lib = [[VFLibrary alloc] initWithFrame:content.bounds];
    [content addSubview:lib positioned:NSWindowBelow relativeTo:nil];  // under the message in the middle
    NSMenu *app = NSApp.mainMenu.itemArray.firstObject.submenu;
    NSEventModifierFlags cmd = NSEventModifierFlagCommand;
    NSInteger at = vf_signin_offered ? 4 : 3;  // after About, Search, Sign In and their separator
    add_item(app, at++, @"New Videos", @selector(showFeed:), @"n", cmd);
    add_item(app, at++, @"Watched", @selector(showWatched:), @"y", cmd);
    if (vf_signin_offered) {
      add_item(app, at++, @"History (signed in)", @selector(showHistory:), @"y", cmd | NSEventModifierFlagShift);
      add_item(app, at++, @"Watch Later (signed in)", @selector(showWatchLater:), @"l", cmd);
    }
    [app insertItem:vf_menu_item(@"Clear Table Cache", @"cache:clear") atIndex:at++];  // the fetched details (cache.rs)
    [app insertItem:NSMenuItem.separatorItem atIndex:at++];
    add_item(app, at++, @"Remember Watched Videos", @selector(toggleRemember:), @"", 0);
    add_item(app, at++, @"Clear Watched List\u2026", @selector(clearWatched:), @"", 0);
    [app insertItem:NSMenuItem.separatorItem atIndex:at];
    NSMenu *t = [[NSMenu alloc] initWithTitle:@"Table"];
    add_item(t, 0, @"Filter\u2026", @selector(focusFilter:), @"f", cmd | NSEventModifierFlagOption);
    add_item(t, 1, @"Re-sort", @selector(resortNow:), @"r", cmd);
    [t addItem:NSMenuItem.separatorItem];
    add_item(t, 3, @"Load 20 More", @selector(load20:), @"", 0);
    add_item(t, 4, @"Load up to 100 More", @selector(load100:), @"", 0);
    add_item(t, 5, @"Search YouTube with These Limits", @selector(searchWithLimits:), @"", 0);
    [t addItem:NSMenuItem.separatorItem];
    [t addItemWithTitle:@"Columns" action:nil keyEquivalent:@""].submenu = [lib menuNamed:@"Columns"];
    [t addItemWithTitle:@"Views" action:nil keyEquivalent:@""].submenu = [lib menuNamed:@"Views"];
    [t addItem:NSMenuItem.separatorItem];
    add_item(t, t.numberOfItems, @"Reset Table Layout", @selector(resetLayout:), @"", 0);
    NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:t.title action:nil keyEquivalent:@""];
    i.submenu = t;
    [NSApp.mainMenu insertItem:i atIndex:2];  // after Edit
    [lib sync:nil];
  });
}

void vf_library_focus_search(void) { [lib focus:search]; }

// The keyboard goes to the rows, unless someone types a filter.
void vf_library_focus_rows(void) {
  vf_on_main(^{
    if (!lib || (lib->filter.currentEditor && lib.window.firstResponder == lib->filter.currentEditor)) return;
    [lib.window makeFirstResponder:lib->grid.table];
  });
}

// The text in the search field, or NULL. The caller frees it with vf_free.
char *vf_library_query(void) {
  __block char *out = NULL;
  vf_on_main_sync(^{
    if (search.stringValue.length) out = strdup(search.stringValue.UTF8String);
  });
  return out;
}

// The table changed: read it again. query, when given, goes into the search field.
void vf_library_sync(const char *query) {
  NSString *q = query ? [NSString stringWithUTF8String:query] : nil;
  vf_on_main(^{
    if (!lib) return;
    if (q) {
      search.stringValue = q;
      lib->note = lib->busy = nil;
    }
    [lib sync:nil];
  });
}

void vf_library_cells(uint64_t generation, uint32_t row, uint64_t fields) {
  vf_on_main(^{ if (lib) [lib->grid redrawRow:row fields:fields generation:generation]; });
}

void vf_library_status(const char *json) {
  NSData *d = [NSData dataWithBytes:json length:strlen(json)];
  vf_on_main(^{
    NSDictionary *s = [NSJSONSerialization JSONObjectWithData:d options:0 error:nil];
    if ([s isKindOfClass:NSDictionary.class]) [lib setStatus:s];
  });
}

void vf_library_info(const char *text) {
  NSString *t = [NSString stringWithUTF8String:text];
  vf_on_main(^{
    if (!lib) return;
    lib->note = t;
    [lib showInfo];
  });
}

BOOL vf_library_says(NSString *text) {
  if (!lib) return NO;
  BOOL here = text && lib->grid.count > 0;
  lib->busy = here ? text : nil;
  [lib showInfo];
  return here;
}
