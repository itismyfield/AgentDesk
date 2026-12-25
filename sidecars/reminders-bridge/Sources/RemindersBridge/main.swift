import Foundation
import CoreGraphics
import Darwin
import EventKit
import SystemConfiguration

struct Fields: Codable {
    let list_id: String
    let title: String
    let notes: String
    let due_at: Date?
    let completed: Bool

    func matches(_ item: DeviceTask) -> Bool {
        list_id == item.list_id && title == item.title && notes == item.notes &&
            due_at.map { floor($0.timeIntervalSince1970) } == item.due_at.map { floor($0.timeIntervalSince1970) } &&
            completed == item.completed
    }
}

struct DeviceTask: Codable, Equatable {
    let id: String
    let list_id: String
    let title: String
    let notes: String
    let due_at: Date?
    let completed: Bool
    let completed_at: Date?
    var marker: String?
    let modified_at: Date?

    init(_ item: EKReminder, markerAllowed: Bool = true) {
        id = item.calendarItemIdentifier
        list_id = item.calendar.calendarIdentifier
        title = item.title ?? ""
        notes = item.notes ?? ""
        due_at = item.dueDateComponents.flatMap { value in
            var components = value
            var calendar = components.calendar ?? Calendar.current
            if let zone = components.timeZone { calendar.timeZone = zone }
            components.calendar = calendar
            return calendar.date(from: components)
        }.map { Date(timeIntervalSince1970: floor($0.timeIntervalSince1970)) }
        completed = item.isCompleted
        completed_at = normalized(item.completionDate)
        modified_at = normalized(item.lastModifiedDate)
        marker = markerAllowed ? item.url.flatMap { url in
            guard url.scheme == "adk-reminders-command", let value = url.host,
                  url.path.isEmpty, url.query == nil, url.fragment == nil, url.user == nil,
                  url.password == nil, url.port == nil else { return nil }
            return UUID(uuidString: value)?.uuidString.lowercased()
        } : nil
    }
}

struct DeviceList: Codable {
    let id: String
    let name: String
}

struct DeviceSnapshot: Codable {
    let lists: [DeviceList]
    let tasks: [DeviceTask]
}

struct Command: Decodable {
    let id: UUID
    let op: String
    let desired: Fields
    let baseline: DeviceTask?
    let device_id: String?
    let recovering: Bool
}

struct Request: Decodable {
    let action: String
    let command: Command?
    let marker_verified: Bool?
}

struct Response: Encodable {
    let kind: String
    var snapshot: DeviceSnapshot? = nil
    var item: DeviceTask? = nil
}

enum Candidate<Item> {
    case absent
    case present(Item)
    case indeterminate

    var item: Item? {
        if case let .present(value) = self { return value }
        return nil
    }

    var uncertain: Bool {
        if case .indeterminate = self { return true }
        return false
    }
}

func confirmedCandidate<Item>(_ candidates: [Item], _ confirm: (Item) -> Bool) -> Candidate<Item> {
    guard !candidates.isEmpty else { return .absent }
    guard candidates.count == 1, let item = candidates.first, confirm(item) else { return .indeterminate }
    return .present(item)
}

enum ExistingDecision: Equatable {
    case write
    case applied
    case changedOnDevice
    case indeterminate
}

func existingDecision(op: String, recovering: Bool, observed: Bool, matchesBaseline: Bool, matchesDesired: Bool) -> ExistingDecision {
    guard observed else { return .indeterminate }
    if recovering {
        if op == "update", matchesDesired { return .applied }
        return matchesBaseline ? .indeterminate : .changedOnDevice
    }
    return matchesBaseline ? .write : .changedOnDevice
}

enum BoundaryFailure: Error { case unavailable }

func normalized(_ date: Date?) -> Date? {
    date.map { Date(timeIntervalSince1970: floor($0.timeIntervalSince1970 * 1000) / 1000) }
}

func screenSession() -> Bool {
    var uid: uid_t = 0
    var gid: gid_t = 0
    guard SCDynamicStoreCopyConsoleUser(nil, &uid, &gid) != nil,
          uid == getuid(), uid == geteuid(), uid != 0,
          let state = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
    return (state[kCGSessionUserIDKey as String] as? NSNumber)?.uint32Value == uid &&
        state[kCGSessionOnConsoleKey as String] as? Bool == true &&
        state[kCGSessionLoginDoneKey as String] as? Bool == true
}

func available() -> Bool {
    screenSession() && EKEventStore.authorizationStatus(for: .reminder) == .fullAccess
}

func locallyExclusive() -> Int32? {
    let length = confstr(_CS_DARWIN_USER_TEMP_DIR, nil, 0)
    guard length > 0, length < 32768 else { return nil }
    var buffer = [CChar](repeating: 0, count: length)
    guard confstr(_CS_DARWIN_USER_TEMP_DIR, &buffer, length) == length else { return nil }
    let path = (String(cString: buffer) as NSString).appendingPathComponent("agentdesk-reminders-bridge.lock")
    let fd = Darwin.open(path, O_CREAT | O_RDWR | O_NOFOLLOW | O_CLOEXEC, 0o600)
    guard fd >= 0 else { return nil }
    var info = stat()
    guard fstat(fd, &info) == 0, info.st_uid == getuid(),
          info.st_mode & S_IFMT == S_IFREG, info.st_mode & 0o077 == 0,
          flock(fd, LOCK_EX | LOCK_NB) == 0 else {
        Darwin.close(fd)
        return nil
    }
    return fd
}

func isoFormatter(fractional: Bool) -> ISO8601DateFormatter {
    let formatter = ISO8601DateFormatter()
    formatter.formatOptions = fractional ? [.withInternetDateTime, .withFractionalSeconds] : [.withInternetDateTime]
    return formatter
}

@MainActor
func publish(_ response: Response) {
    let encoder = JSONEncoder()
    encoder.dateEncodingStrategy = .custom { value, encoder in
        var container = encoder.singleValueContainer()
        try container.encode(isoFormatter(fractional: true).string(from: value))
    }
    guard var data = try? encoder.encode(response) else { exit(1) }
    data.append(10)
    do { try FileHandle.standardOutput.write(contentsOf: data) } catch { exit(1) }
}

@MainActor
final class Bridge {
    private let store = EKEventStore()

    func fresh() async throws -> ([EKCalendar], [EKReminder]) {
        guard available() else { throw BoundaryFailure.unavailable }
        store.reset()
        let calendars = store.calendars(for: .reminder)
        if calendars.isEmpty || !available() { throw BoundaryFailure.unavailable }
        let predicate = store.predicateForReminders(in: calendars)
        let items = await withCheckedContinuation { continuation in
            store.fetchReminders(matching: predicate) { continuation.resume(returning: $0) }
        }
        guard available(), let items else { throw BoundaryFailure.unavailable }
        return (calendars, items)
    }

    func perform(_ request: Request) async -> Response {
        guard let (calendars, reminders) = try? await fresh() else { return Response(kind: "unavailable") }
        if request.action == "snapshot" {
            return Response(kind: "snapshot", snapshot: DeviceSnapshot(
                lists: calendars.map { DeviceList(id: $0.calendarIdentifier, name: $0.title) },
                tasks: reminders.map { DeviceTask($0, markerAllowed: request.marker_verified == true) }))
        }
        guard request.action == "command", let command = request.command else { return Response(kind: "unavailable") }
        let marker = command.id.uuidString.lowercased()
        guard command.op == "create" || (command.device_id != nil && command.baseline != nil) else {
            return Response(kind: "indeterminate")
        }
        let markerMatch: Candidate<EKReminder> = command.op == "create" && request.marker_verified == true
            ? confirmedCandidate(reminders.filter { DeviceTask($0).marker == marker }) {
                $0.refresh() && DeviceTask($0).marker == marker
            }
            : .absent
        let matchingDevice = confirmedCandidate(reminders.filter { $0.calendarItemIdentifier == command.device_id }) {
            $0.refresh() && $0.calendarItemIdentifier == command.device_id
        }
        guard !matchingDevice.uncertain, !markerMatch.uncertain else { return Response(kind: "indeterminate") }
        let current = matchingDevice.item.map { DeviceTask($0, markerAllowed: request.marker_verified == true) }
        var baseline = command.baseline
        if request.marker_verified != true { baseline?.marker = nil }
        if command.op == "create", command.recovering {
            guard request.marker_verified == true, let recovered = markerMatch.item.map({ DeviceTask($0) }) else {
                return Response(kind: "indeterminate")
            }
            return Response(kind: command.desired.matches(recovered) ? "applied" : "changed_on_device", item: recovered)
        }
        if command.op != "create" {
            switch existingDecision(op: command.op, recovering: command.recovering, observed: current != nil,
                                    matchesBaseline: current == baseline,
                                    matchesDesired: current.map(command.desired.matches) ?? false) {
            case .indeterminate: return Response(kind: "indeterminate")
            case .applied: return Response(kind: "applied", item: current)
            case .changedOnDevice: return Response(kind: "changed_on_device", item: current)
            case .write: break
            }
        }
        guard available() else { return Response(kind: "unavailable") }
        do {
            if command.op == "delete", let item = matchingDevice.item {
                let identifier = item.calendarItemIdentifier
                try store.remove(item, commit: true)
                guard let (_, after) = try? await fresh() else { return Response(kind: "indeterminate") }
                switch confirmedCandidate(after.filter { $0.calendarItemIdentifier == identifier }, { $0.refresh() && $0.calendarItemIdentifier == identifier }) {
                case .absent: return Response(kind: "applied")
                case .present(let remaining):
                    return Response(kind: "changed_on_device", item: DeviceTask(remaining, markerAllowed: request.marker_verified == true))
                case .indeterminate: return Response(kind: "indeterminate")
                }
            }
            guard let list = calendars.first(where: { $0.calendarIdentifier == command.desired.list_id }),
                  list.allowsContentModifications else { return Response(kind: "indeterminate") }
            let item: EKReminder
            if command.op == "create" {
                guard markerMatch.item == nil else { return Response(kind: "indeterminate") }
                item = EKReminder(eventStore: store)
                if request.marker_verified == true {
                    item.url = URL(string: "adk-reminders-command://\(marker)")
                }
            } else if command.op == "update", let existing = matchingDevice.item {
                if let current, command.desired.matches(current) { return Response(kind: "applied", item: current) }
                item = existing
            } else { return Response(kind: "indeterminate") }
            if item.calendar?.calendarIdentifier != list.calendarIdentifier { item.calendar = list }
            if item.title != command.desired.title { item.title = command.desired.title }
            if (item.notes ?? "") != command.desired.notes { item.notes = command.desired.notes }
            if current?.due_at != command.desired.due_at {
                item.dueDateComponents = command.desired.due_at.map { date in
                    var calendar = Calendar(identifier: .gregorian)
                    calendar.timeZone = TimeZone(secondsFromGMT: 0)!
                    return calendar.dateComponents([.calendar, .timeZone, .year, .month, .day, .hour, .minute, .second], from: date)
                }
            }
            if item.isCompleted != command.desired.completed { item.isCompleted = command.desired.completed }
            try store.save(item, commit: true)
            let identifier = item.calendarItemIdentifier
            guard let (_, after) = try? await fresh(),
                  case .present(let saved) = confirmedCandidate(after.filter { $0.calendarItemIdentifier == identifier }, { $0.refresh() && $0.calendarItemIdentifier == identifier }) else {
                return Response(kind: "indeterminate")
            }
            let observed = DeviceTask(saved, markerAllowed: request.marker_verified == true)
            return Response(kind: command.desired.matches(observed) ? "applied" : "changed_on_device", item: observed)
        } catch {
            return Response(kind: "indeterminate")
        }
    }
}

if CommandLine.arguments == [CommandLine.arguments[0], "--request-access"] {
    guard screenSession() else { exit(1) }
    Task { @MainActor in
        let store = EKEventStore()
        let granted = (try? await store.requestFullAccessToReminders()) == true
        exit(granted ? 0 : 1)
    }
    RunLoop.main.run()
    exit(1)
}
@_silgen_name("responsibility_spawnattrs_setdisclaim")
func setDisclaim(_ attributes: UnsafeMutablePointer<posix_spawnattr_t?>, _ disclaim: Int32) -> Int32

func becomeResponsible() {
    guard getenv("ADK_BRIDGE_OWN") == nil, let path = Bundle.main.executablePath else { return }
    setenv("ADK_BRIDGE_OWN", "1", 1)
    var attributes: posix_spawnattr_t?
    guard posix_spawnattr_init(&attributes) == 0,
          posix_spawnattr_setflags(&attributes, Int16(POSIX_SPAWN_SETEXEC)) == 0,
          setDisclaim(&attributes, 1) == 0 else { exit(1) }
    var arguments: [UnsafeMutablePointer<CChar>?] = [strdup(path), nil]
    posix_spawn(nil, path, nil, &attributes, &arguments, environ)
    exit(1)
}

guard CommandLine.arguments.count == 1 else { exit(1) }
becomeResponsible()
guard available(), let lock = locallyExclusive() else { exit(1) }
let bridge = MainActor.assumeIsolated { Bridge() }
let observer = NotificationCenter.default.addObserver(forName: .EKEventStoreChanged, object: nil, queue: .main) { _ in
    MainActor.assumeIsolated { publish(Response(kind: "changed")) }
}
MainActor.assumeIsolated { publish(Response(kind: "ready")) }
DispatchQueue.global(qos: .utility).async {
    let decoder = JSONDecoder()
    decoder.dateDecodingStrategy = .custom { decoder in
        let container = try decoder.singleValueContainer()
        let raw = try container.decode(String.self)
        guard let date = isoFormatter(fractional: true).date(from: raw) ?? isoFormatter(fractional: false).date(from: raw) else {
            throw BoundaryFailure.unavailable
        }
        return date
    }
    while let line = readLine() {
        guard let request = try? decoder.decode(Request.self, from: Data(line.utf8)) else { exit(1) }
        let ready = DispatchSemaphore(value: 0)
        Task { @MainActor in
            publish(await bridge.perform(request))
            ready.signal()
        }
        ready.wait()
    }
    exit(0)
}
withExtendedLifetime((observer, lock)) { RunLoop.main.run() }
