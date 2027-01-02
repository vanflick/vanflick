// The YouTube cookie for sign-in lives only in the macOS login Keychain, as one generic password item per
// build (docs/signin.md). It is read into memory when the extractor needs it and handed to the extractor over a socket, never through a file.
#import <Foundation/Foundation.h>
#import <Security/Security.h>

// SecKeychainSetUserInteractionAllowed is deprecated with the rest of the file-based keychain's calls, and is what keeps
// that keychain from opening a window.
#pragma clang diagnostic ignored "-Wdeprecated-declarations"

static NSDictionary *query(const char *service, const char *account) {
  return @{
    (id)kSecClass : (id)kSecClassGenericPassword,
    (id)kSecAttrService : [NSString stringWithUTF8String:service],
    (id)kSecAttrAccount : [NSString stringWithUTF8String:account],
  };
}

// macOS opens no window while `f` runs: what it would ask about comes back as an error at once. That switch is the whole
// process's, so the caller lets only one of these run at a time.
static OSStatus quietly(OSStatus (^f)(void)) {
  Boolean before = true;
  SecKeychainGetUserInteractionAllowed(&before);
  OSStatus st = SecKeychainSetUserInteractionAllowed(false);
  if (st != errSecSuccess) return st;
  st = f();
  SecKeychainSetUserInteractionAllowed(before);
  return st;
}

// Store the secret, in place of this build's earlier one (changed where it is, so there is never a moment without any).
// Returns 0 or an OSStatus; never asks.
int vf_keychain_set(const char *service, const char *account, const char *label, const uint8_t *data, size_t len) {
  @autoreleasepool {
    NSMutableDictionary *q = [query(service, account) mutableCopy];
    NSData *d = [NSData dataWithBytes:data length:len];
    return (int)quietly(^OSStatus {
      OSStatus st = SecItemUpdate((__bridge CFDictionaryRef)q, (__bridge CFDictionaryRef) @{(id)kSecValueData : d});
      if (st != errSecItemNotFound) return st;
      q[(id)kSecValueData] = d;
      q[(id)kSecAttrLabel] = [NSString stringWithUTF8String:label];
      q[(id)kSecAttrAccessible] = (id)kSecAttrAccessibleWhenUnlocked;
      return SecItemAdd((__bridge CFDictionaryRef)q, NULL);
    });
  }
}

// Read the secret into a new buffer (*out, *len); the caller frees it with vf_keychain_free. Returns 0, or
// errSecItemNotFound (-25300) when there is none, or another OSStatus. Without `ask` macOS opens no window: what it
// would have asked about comes back as an error at once. That switch is the whole process's, so the caller lets only one
// read run at a time.
int vf_keychain_get(const char *service, const char *account, int ask, uint8_t **out, size_t *len) {
  @autoreleasepool {
    NSMutableDictionary *q = [query(service, account) mutableCopy];
    q[(id)kSecReturnData] = @YES;
    q[(id)kSecMatchLimit] = (id)kSecMatchLimitOne;
    __block CFTypeRef result = NULL;
    OSStatus (^copy)(void) = ^{ return SecItemCopyMatching((__bridge CFDictionaryRef)q, &result); };
    OSStatus st = ask ? copy() : quietly(copy);
    if (st != errSecSuccess) return (int)st;
    NSData *d = (__bridge_transfer NSData *)result;
    *len = d.length;
    *out = malloc(d.length ? d.length : 1);
    memcpy(*out, d.bytes, d.length);
    return 0;
  }
}

// Wipe and free a buffer from vf_keychain_get.
void vf_keychain_free(uint8_t *p, size_t len) {
  if (!p) return;
  memset_s(p, len, 0, len);
  free(p);
}

// Never asks: an entry of another build's comes back as an error.
int vf_keychain_delete(const char *service, const char *account) {
  @autoreleasepool {
    NSDictionary *q = query(service, account);
    return (int)quietly(^{ return SecItemDelete((__bridge CFDictionaryRef)q); });
  }
}

// The accounts of every entry of this service, the newest first, one per line (names only; reading them asks nothing).
// NULL when there is none. Freed with free().
char *vf_keychain_accounts(const char *service) {
  @autoreleasepool {
    NSDictionary *q = @{
      (id)kSecClass : (id)kSecClassGenericPassword,
      (id)kSecAttrService : [NSString stringWithUTF8String:service],
      (id)kSecReturnAttributes : @YES,
      (id)kSecMatchLimit : (id)kSecMatchLimitAll,
    };
    __block CFTypeRef result = NULL;
    OSStatus st = quietly(^{ return SecItemCopyMatching((__bridge CFDictionaryRef)q, &result); });
    if (st != errSecSuccess || !result) return NULL;
    NSArray<NSDictionary *> *found = (__bridge_transfer NSArray *)result;
    found = [found sortedArrayUsingComparator:^(NSDictionary *a, NSDictionary *b) {
      return [b[(id)kSecAttrModificationDate] compare:a[(id)kSecAttrModificationDate]];
    }];
    NSArray *names = [found valueForKey:(id)kSecAttrAccount];
    return strdup([names componentsJoinedByString:@"\n"].UTF8String);
  }
}

// What a program's signature says of it: its hash (cdhash), identifier and team. nil when it has none.
static NSDictionary *signature(SecStaticCodeRef code) {
  CFDictionaryRef info = NULL;
  if (!code || SecCodeCopySigningInformation(code, kSecCSSigningInformation, &info) != errSecSuccess) return nil;
  return (__bridge_transfer NSDictionary *)info;
}

static NSDictionary *own_signature(void) {
  SecCodeRef me = NULL;
  if (SecCodeCopySelf(kSecCSDefaultFlags, &me) != errSecSuccess) return nil;
  NSDictionary *d = signature((SecStaticCodeRef)me);
  CFRelease(me);
  return d;
}

// This build's hash in hex (at least 41 bytes at `out`), which is what the Keychain knows a build without an Apple
// certificate by. Returns 0, or -1 for an unsigned program.
int vf_own_code_hash(char *out) {
  @autoreleasepool {
    NSData *h = own_signature()[(id)kSecCodeInfoUnique];
    if (h.length < 20) return -1;
    for (int i = 0; i < 20; i++) snprintf(out + 2 * i, 3, "%02x", ((const uint8_t *)h.bytes)[i]);
    return 0;
  }
}

// Whether the process `pid` runs the program at `path`, unchanged since it was signed, with this identifier and, when
// this build has one, the same team. Returns 0; 1: not such a program; 2: the process runs something else; 3: it is this
// very build.
int vf_runs_build(int pid, const char *path, const char *identifier) {
  @autoreleasepool {
    SecStaticCodeRef file = NULL;
    SecCodeRef running = NULL;
    NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
    int answer = 1;
    if (SecStaticCodeCreateWithPath((__bridge CFURLRef)url, kSecCSDefaultFlags, &file) == errSecSuccess &&
        SecStaticCodeCheckValidity(file, kSecCSStrictValidate | kSecCSCheckAllArchitectures, NULL) == errSecSuccess) {
      NSDictionary *d = signature(file);
      NSDictionary *me = own_signature();
      NSString *team = me[(id)kSecCodeInfoTeamIdentifier];
      BOOL same = [d[(id)kSecCodeInfoIdentifier] isEqual:[NSString stringWithUTF8String:identifier]] &&
                  (!team || [team isEqual:d[(id)kSecCodeInfoTeamIdentifier]]);
      if (same) {
        answer = 2;
        NSDictionary *who = @{(id)kSecGuestAttributePid : @(pid)};
        if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)who, kSecCSDefaultFlags, &running) == errSecSuccess &&
            SecCodeCheckValidity(running, kSecCSDefaultFlags, NULL) == errSecSuccess &&
            [signature((SecStaticCodeRef)running)[(id)kSecCodeInfoUnique] isEqual:d[(id)kSecCodeInfoUnique]])
          answer = [me[(id)kSecCodeInfoUnique] isEqual:d[(id)kSecCodeInfoUnique]] ? 3 : 0;
      }
    }
    if (file) CFRelease(file);
    if (running) CFRelease(running);
    return answer;
  }
}
