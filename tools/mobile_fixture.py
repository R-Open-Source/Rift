"""Disposable SSH fixture for iOS UI tests. It cannot execute arbitrary commands."""
import asyncio
import asyncssh


class Login(asyncssh.SSHServer):
    def password_auth_supported(self):
        return True

    def validate_password(self, username, password):
        return username == "demo" and password == "riftfixture"


async def shell(process):
    if process.command:
        process.exit(1)
        return
    process.stdout.write("\033[36mRift\033[0m  ·  \033[32mSSH 连接成功\033[0m\n")
    process.stdout.write("测试环境  /  仅限本机回环\n\n")
    while True:
        process.stdout.write("\033[32mdemo\033[0m@\033[36mdev\033[0m ~ $ ")
        while True:
            try:
                line = await process.stdin.readline()
                break
            except asyncssh.TerminalSizeChanged:
                pass
        if not line or line.strip() == "exit":
            process.exit(0)
            return
        if line.strip() == "pwd":
            process.stdout.write("/home/demo\n")


async def main():
    async with await asyncssh.listen(
        "127.0.0.1", 42172, server_factory=Login,
        server_host_keys=[asyncssh.generate_private_key("ssh-ed25519")],
        process_factory=shell,
    ) as server:
        print("Loopback SSH ready")
        await server.wait_closed()


if __name__ == "__main__":
    asyncio.run(main())
