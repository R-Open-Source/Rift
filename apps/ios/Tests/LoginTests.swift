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
        let scan = app.buttons["reign.scan"]
        XCTAssertTrue(scan.exists)
        XCTAssertTrue(app.descendants(matching: .any)["reign.paste"].exists)
        let key = app.buttons["reign.deviceKey"]
        key.tap()
        let copy = app.buttons["reign.copyPublic"]
        XCTAssertTrue(copy.waitForExistence(timeout: 12))
        copy.tap()
        XCTAssertTrue(app.staticTexts["已复制设备公钥"].waitForExistence(timeout: 5))
        key.tap()
        scan.tap()
        let cancel = app.buttons["reign.scan.cancel"]
        XCTAssertTrue(cancel.waitForExistence(timeout: 8))
        XCTAssertTrue(app.descendants(matching: .any)["reign.scan.photo"].exists)
        cancel.tap()
        XCTAssertTrue(cancel.waitForNonExistence(timeout: 5))
        let origin = app.textFields["reign.origin"]
        origin.tap()
        origin.typeText("route://demo.invalid#sha256=" + String(repeating: "a", count: 64))
        app.buttons["reign.login"].tap()
        XCTAssertTrue(app.buttons["reign.confirmLink"].waitForExistence(timeout: 12))
        XCTAssertFalse(app.secureTextFields["reign.password"].exists)
        XCTAssertFalse(app.textFields["reign.pin"].exists)
        let preview = XCTAttachment(screenshot: app.screenshot())
        preview.name = "Rift-iOS-Route"
        preview.lifetime = .keepAlways
        add(preview)
        app.buttons["reign.cancelLink"].tap()
        XCTAssertTrue(app.buttons["reign.login"].waitForExistence(timeout: 5))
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
