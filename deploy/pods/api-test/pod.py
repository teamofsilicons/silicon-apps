"""Holds the network of one server copy, as a pod does. The server accepts plain HTTP for Accounts, Organizations and Ting
only on loopback, so this hands those ports on to the stand-ins. It refuses to run where a way out to the internet exists:
without a setting the server would ask the real services."""
import asyncio
import signal
import sys


async def copy(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except OSError:
        pass
    finally:
        writer.close()


async def forward(host, port):
    async def connected(reader, writer):
        try:
            far_reader, far_writer = await asyncio.open_connection(host, port)
        except OSError:
            return writer.close()
        await asyncio.gather(copy(reader, far_writer), copy(far_reader, writer))
    await asyncio.start_server(connected, '127.0.0.1', port)


def way_out():
    """Whether this network has a default route, over IPv4 or IPv6."""
    with open('/proc/net/route') as file:
        four = [line.split() for line in file][1:]
    try:
        with open('/proc/net/ipv6_route') as file:
            six = [line.split() for line in file]
    except FileNotFoundError:
        six = []
    return any(route[1] == route[7] == '00000000' for route in four) or any(route[0] == '0' * 32 and route[1] == '00' and route[9] != 'lo' for route in six)


async def main(host, *ports):
    if way_out():
        sys.exit('This network has a way out. The test must not reach real services.')
    for port in ports:
        await forward(host, int(port))
    print('ready', flush=True)
    stop = asyncio.Event()
    asyncio.get_running_loop().add_signal_handler(signal.SIGTERM, stop.set)
    await stop.wait()


if __name__ == '__main__':
    asyncio.run(main(*sys.argv[1:]))
