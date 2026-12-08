// The system's sound outputs, for the output test (output.ts): list them, or make one the default output, with Core
// Audio's own API (what Sound settings does). The test restores the device that was selected before.
//   swift packages/measure/src/output.swift list          one JSON line per output device: id, name, default, running
//   swift packages/measure/src/output.swift set <id>      make <id> the default output
import CoreAudio
import Foundation

let system = AudioObjectID(kAudioObjectSystemObject)

func get<T>(_ obj: AudioObjectID, _ sel: AudioObjectPropertySelector, _ value: inout T,
            _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> OSStatus {
  var a = AudioObjectPropertyAddress(mSelector: sel, mScope: scope, mElement: kAudioObjectPropertyElementMain)
  var size = UInt32(MemoryLayout<T>.size)
  return AudioObjectGetPropertyData(obj, &a, 0, nil, &size, &value)
}

func outputs() -> [AudioDeviceID] {
  var a = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDevices, mScope: kAudioObjectPropertyScopeGlobal,
                                     mElement: kAudioObjectPropertyElementMain)
  var size: UInt32 = 0
  guard AudioObjectGetPropertyDataSize(system, &a, 0, nil, &size) == noErr else { return [] }
  var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
  guard AudioObjectGetPropertyData(system, &a, 0, nil, &size, &ids) == noErr else { return [] }
  return ids.filter { d in
    var s = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreams, mScope: kAudioDevicePropertyScopeOutput,
                                       mElement: kAudioObjectPropertyElementMain)
    var n: UInt32 = 0
    return AudioObjectGetPropertyDataSize(d, &s, 0, nil, &n) == noErr && n > 0
  }
}

var current = AudioDeviceID(0)
_ = get(system, kAudioHardwarePropertyDefaultOutputDevice, &current)
let args = CommandLine.arguments.dropFirst()
switch args.first {
case "list":
  for d in outputs() {
    var name: Unmanaged<CFString>?
    _ = get(d, kAudioObjectPropertyName, &name)
    var running: UInt32 = 0
    _ = get(d, kAudioDevicePropertyDeviceIsRunningSomewhere, &running)
    let n = (name?.takeRetainedValue() as String?) ?? ""
    let line: [String: Any] = ["id": Int(d), "name": n, "default": d == current, "running": running != 0]
    print(String(data: try! JSONSerialization.data(withJSONObject: line, options: [.sortedKeys]), encoding: .utf8)!)
  }
case "set":
  guard let s = args.dropFirst().first, var id = AudioDeviceID(s), outputs().contains(id) else {
    FileHandle.standardError.write("set needs the id of an output device\n".data(using: .utf8)!)
    exit(2)
  }
  var a = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultOutputDevice, mScope: kAudioObjectPropertyScopeGlobal,
                                     mElement: kAudioObjectPropertyElementMain)
  let rc = AudioObjectSetPropertyData(system, &a, 0, nil, UInt32(MemoryLayout<AudioDeviceID>.size), &id)
  exit(rc == noErr ? 0 : 1)
default:
  FileHandle.standardError.write("usage: output.swift list | set <id>\n".data(using: .utf8)!)
  exit(2)
}
