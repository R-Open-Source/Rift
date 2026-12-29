package org.ropensource.rift

import org.junit.Assert.*
import org.junit.Test

class HostTest {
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
