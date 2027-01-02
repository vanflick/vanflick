// The YouTube cookie for sign-in lives only in the macOS login Keychain, as one generic password item. It is read
// into memory when the extractor needs it and handed to the extractor over a socket, never through a file.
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

// Store (replace) the secret. Returns 0 or an OSStatus.
int vf_keychain_set(const char *service, const char *account, const char *label, const uint8_t *data, size_t len) {
  @autoreleasepool {
    NSDictionary *q = query(service, account);
    SecItemDelete((__bridge CFDictionaryRef)q);
    NSMutableDictionary *add = [q mutableCopy];
    add[(id)kSecValueData] = [NSData dataWithBytes:data length:len];
    add[(id)kSecAttrLabel] = [NSString stringWithUTF8String:label];
    add[(id)kSecAttrAccessible] = (id)kSecAttrAccessibleWhenUnlocked;
    return (int)SecItemAdd((__bridge CFDictionaryRef)add, NULL);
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
    CFTypeRef result = NULL;
    Boolean before = true;
    if (!ask) {
      SecKeychainGetUserInteractionAllowed(&before);
      OSStatus off = SecKeychainSetUserInteractionAllowed(false);
      if (off != errSecSuccess) return (int)off;
    }
    OSStatus st = SecItemCopyMatching((__bridge CFDictionaryRef)q, &result);
    if (!ask) SecKeychainSetUserInteractionAllowed(before);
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

int vf_keychain_delete(const char *service, const char *account) {
  @autoreleasepool {
    return (int)SecItemDelete((__bridge CFDictionaryRef)query(service, account));
  }
}
