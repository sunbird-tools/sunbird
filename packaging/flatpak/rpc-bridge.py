"""Lets apps outside the sandbox reach Discord's rich presence socket.

Discord binds discord-ipc-0 in the sandbox's private XDG_RUNTIME_DIR. The app's
own folder under it is the one the host sees without any permission, so this
listens there and pipes each connection through.
"""

import asyncio
import os

runtime = os.environ["XDG_RUNTIME_DIR"]
discord = f"{runtime}/discord-ipc-0"
shared = f"{runtime}/app/{os.environ['FLATPAK_ID']}/discord-ipc-0"


async def pipe(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except ConnectionError:
        pass
    finally:
        writer.close()


async def serve(reader, writer):
    try:
        upstream_reader, upstream_writer = await asyncio.open_unix_connection(discord)
    except OSError:
        writer.close()
        return
    await asyncio.gather(pipe(reader, upstream_writer), pipe(upstream_reader, writer))


async def listening(path):
    try:
        _, writer = await asyncio.open_unix_connection(path)
    except OSError:
        return False
    writer.close()
    return True


async def main():
    # A second start leaves the first one's bridge in place.
    if await listening(shared):
        return
    started_by = os.getppid()
    server = await asyncio.start_unix_server(serve, shared)
    # The sandbox lives as long as any process in it, so this has to quit with
    # Discord. A restart replaces the process that started it, so wait for the
    # socket to stay gone too.
    gone = 0
    async with server:
        while gone < 6:
            await asyncio.sleep(5)
            gone = gone + 1 if os.getppid() != started_by and not await listening(discord) else 0
    os.unlink(shared)


asyncio.run(main())
