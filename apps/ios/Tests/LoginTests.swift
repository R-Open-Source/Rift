import XCTest

final class LoginTests: XCTestCase {
    @MainActor
    func testConnectAndType() throws {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launch()
        XCTAssertTrue(app.textFields["host.address"].waitForExistence(timeout: 15))
        #if RIFT_ONLINE
        let account = app.buttons["reign.open"]
        XCTAssertTrue(account.exists)
        account.tap()
        XCTAssertTrue(app.buttons["reign.login"].waitForExistence(timeout: 10))
        let accountProof = XCTAttachment(screenshot: app.screenshot())
        accountProof.name = "Rift-iOS-Reign"
        accountProof.lifetime = .keepAlways
        add(accountProof)
        app.buttons["reign.done"].tap()
        XCTAssertTrue(app.buttons["reign.login"].waitForNonExistence(timeout: 5))
        #else
        XCTAssertFalse(app.buttons["reign.open"].exists)
        #endif
        func fill(_ element: XCUIElement, _ value: String) {
            XCTAssertTrue(element.waitForExistence(timeout: 15))
            element.tap()
            element.typeText(value)
        }
        fill(app.textFields["host.address"], "demo@127.0.0.1:42172")
        XCTAssertEqual(app.textFields["host.port"].value as? String, "42172")
        XCTAssertEqual(app.textFields["host.user"].value as? String, "demo")
        fill(app.secureTextFields["host.password"], "riftfixture")
        if app.keyboards.firstMatch.exists {
            app.scrollViews.firstMatch.swipeUp()
        }
        let connect = app.buttons["host.connect"]
        XCTAssertTrue(connect.waitForExistence(timeout: 5))
        connect.tap()
        let trust = app.buttons["ssh.accept"]
        XCTAssertTrue(trust.waitForExistence(timeout: 18))
        trust.tap()
        let grid = app.descendants(matching: .any)["ssh.grid"]
        XCTAssertTrue(app.buttons["Esc"].waitForExistence(timeout: 12))
        XCTAssertTrue(grid.exists)
        grid.tap()
        grid.typeText("pwd\n")
        let expected = NSPredicate(format: "value CONTAINS %@", "/home/demo")
        expectation(for: expected, evaluatedWith: grid)
        waitForExpectations(timeout: 10)
        let snapshot = XCTAttachment(screenshot: app.screenshot())
        snapshot.name = "Rift-iOS-Terminal"
        snapshot.lifetime = .keepAlways
        add(snapshot)
        app.buttons["ssh.back"].tap()
        XCTAssertTrue(app.buttons["host.saved"].waitForExistence(timeout: 8))
        app.terminate()
        app.launch()
        XCTAssertTrue(app.buttons["host.saved"].waitForExistence(timeout: 8))
        app.buttons["host.saved"].tap()
        XCTAssertTrue(app.buttons["Esc"].waitForExistence(timeout: 12))
        XCTAssertFalse(trust.exists)
        app.buttons["ssh.back"].tap()
    }
}
