package org.ropensource.rift

import org.junit.Assert.*
import org.junit.Test

class HostTest {
    @Test fun syncPreservesSkippedKeysAndNeverChangesCredentialsAcrossEndpoints() {
        val old = Host(host = "box", user = "demo", password = "before", privateKey = "key-a", passphrase = "unlock", certificate = "cert")
        val fresh = Host(host = "box", user = "demo", password = "after")
        val merged = old.withSyncedLogin(fresh)
        assertTrue(merged.password == "after" && merged.privateKey == "key-a" && merged.passphrase == "unlock" && merged.certificate == "cert")
        val rotated = merged.withSyncedLogin(fresh.copy(privateKey = "key-b"))
        assertTrue(rotated.passphrase.isEmpty() && rotated.certificate.isEmpty())
        assertTrue(runCatching { old.withSyncedLogin(fresh.copy(port = "2022")) }.isFailure)
        assertTrue(runCatching { old.withSyncedLogin(fresh.copy(host = "new")) }.isFailure)
        assertTrue(runCatching { old.withSyncedLogin(fresh.copy(user = "other")) }.isFailure)
    }

    @Test fun normalizeHostAndKeepIpv6Intact() {
        val h = Host().address("ssh://demo@[2001:db8::1]:2222").normalized()!!
        assertEquals("2001:db8::1", h.host)
        assertEquals("demo@[2001:db8::1]:2222", h.endpoint)
        assertEquals("demo@host:2202", Host(host = "host:2202", user = "demo").normalized()?.endpoint)
        assertNull(Host(host = "host", user = "demo", port = "0").normalized())
        assertNull(Host(host = "host", user = "demo", port = "65536").normalized())
    }

    @Test fun addressPreviewsTheSamePortAndUserThatWillBeUsedToConnect() {
        val draft = Host(user = "dev")
        assertEquals("2223", draft.address("127.0.0.1:2223").port)
        val parsed = draft.address("demo@127.0.0.1:2223")
        assertEquals("127.0.0.1", parsed.host)
        assertEquals("demo", parsed.user)
        assertEquals("2223", parsed.port)
        assertEquals("demo@127.0.0.1:2223", parsed.normalized()?.endpoint)
        assertEquals("dev@[2001:db8::1]", draft.address("2001:db8::1").normalized()?.endpoint)
        assertNull(draft.address("host:xyz").normalized())
        assertNull(draft.address("host:").normalized())
    }

    @Test fun newEndpointDoesNotReusePasswords() {
        val h = Host(host = "dev", user = "demo", password = "a", privateKey = "b", passphrase = "c")
        val other = h.address("ops@build:2222")
        assertEquals("ops@build:2222", other.endpoint)
        assertTrue(other.password.isEmpty() && other.privateKey.isEmpty() && other.passphrase.isEmpty())
        assertEquals("SSH Host", h.toString())
    }
}
