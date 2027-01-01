import SwiftUI

/// Drive lights and speed, under the Mac's screen.
struct StatusBar: View {
    @ObservedObject var emulator: Emulator
    @ObservedObject var capture: CaptureState

    var body: some View {
        HStack(spacing: 14) {
            drive(0, emulator.status.drives.0.motor != 0, Int(emulator.status.drives.0.track), emulator.status.drives.0.waiting != 0)
            if emulator.running?.floppyDrives == 2 {
                drive(1, emulator.status.drives.1.motor != 0, Int(emulator.status.drives.1.track), emulator.status.drives.1.waiting != 0)
            }
            if emulator.running?.hasCD == true { cd }
            if !(emulator.running?.hardDisks.isEmpty ?? true) {
                HStack(spacing: 5) {
                    Light(on: emulator.hardDiskLight, color: .orange)
                    Text("HD")
                }
            }
            Spacer()
            Text(hint).foregroundStyle(.secondary).lineLimit(1)
            Text(speed).monospacedDigit()
        }
        .font(.system(size: 11))
        .padding(.horizontal, 10)
        .frame(height: 26)
        .background(.bar)
    }
    private var hint: String {
        if let busy = emulator.busy { return busy }
        if emulator.justSaved { return "State saved" }
        if emulator.status.halted != 0 { return "The Mac has halted. Reset it from the Machine menu." }
        if emulator.status.testing != 0 {
            return "The Mac is testing its memory. The screen is black until that is done."
        }
        if emulator.configuration.freeMouse { return "F12 opens settings" }
        return capture.on ? "Control-Option releases the mouse" : "Click the screen to use the mouse. F12 opens settings"
    }
    private var speed: String {
        if emulator.paused { return "Paused" }
        let status = emulator.status
        let percent = "\(Int(status.speed_percent.rounded()))%"
        guard status.acceleration > 1 else { return percent }
        return "\(percent), processor ×\(String(format: "%.1f", status.acceleration))"
    }
    private var cd: some View {
        Menu {
            Button("Insert disc…") {
                if let url = Panels.open() { emulator.insertCD(url) }
            }
            Button("Force eject") { emulator.ejectCD() }
                .disabled(emulator.cd == nil && emulator.status.cd_waiting == 0)
        } label: {
            HStack(spacing: 5) {
                Image(systemName: "opticaldisc")
                Text(emulator.cd.map { ($0 as NSString).lastPathComponent } ?? "No CD")
                    .lineLimit(1).truncationMode(.middle)
                if emulator.status.cd_waiting != 0 { Text("(next disc waiting)").foregroundStyle(.secondary) }
            }
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .fixedSize()
    }
    private func drive(_ i: Int, _ motor: Bool, _ track: Int, _ waiting: Bool) -> some View {
        Menu {
            Button("Insert disk…") {
                if let url = Panels.open() { emulator.insert(url, drive: i) }
            }
            Button("Force eject") { emulator.eject(i) }.disabled(emulator.disks[i] == nil && !waiting)
        } label: {
            HStack(spacing: 5) {
                Light(on: motor, color: .green)
                Text(emulator.disks[i].map { ($0 as NSString).lastPathComponent } ?? "Empty")
                    .lineLimit(1).truncationMode(.middle)
                if motor { Text("\(track)").monospacedDigit().foregroundStyle(.secondary) }
                if waiting { Text("(next disk waiting)").foregroundStyle(.secondary) }
            }
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .fixedSize()
    }
}

private struct Light: View {
    let on: Bool
    let color: Color
    var body: some View {
        RoundedRectangle(cornerRadius: 1.5)
            .fill(on ? color : Color.gray.opacity(0.35))
            .frame(width: 12, height: 6)
    }
}

final class CaptureState: ObservableObject {
    @Published var on = false
}
