/// Waits until `condition` holds, checking every 10 ms. Give the test a time limit.
@MainActor
func waitUntil(_ condition: () throws -> Bool) async throws {
    while try condition() == false {
        try await Task.sleep(for: .milliseconds(10))
    }
}
