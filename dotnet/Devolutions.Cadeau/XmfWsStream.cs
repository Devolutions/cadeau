using System;
using System.IO;
using System.Net.WebSockets;
using System.Threading;
using System.Threading.Tasks;

namespace Devolutions.Cadeau
{
    public class XmfWsStream : Stream
    {
        public override bool CanRead => false;
        public override bool CanWrite => true;
        public override bool CanSeek => false;

        private ClientWebSocket ws;

        public XmfWsStream(ClientWebSocket webSocket)
        {
            this.ws = webSocket;
        }

#if NET10_0_OR_GREATER
        private CancellationTokenSource pushEventsCts;

        private Task closing;

        // Reads the push events the gateway sends, until the WebSocket closes or this stream is disposed.
        internal void ListenForPushEvents(OnViewersChanged onViewersChanged)
        {
            this.pushEventsCts = new CancellationTokenSource();
            _ = ListenAsync(this.ws, onViewersChanged, this.pushEventsCts.Token);

            static async Task ListenAsync(ClientWebSocket webSocket, OnViewersChanged onViewersChanged, CancellationToken cancellationToken)
            {
                try
                {
                    await GatewayPushEvents.ReceiveUntilCloseAsync(webSocket, onViewersChanged, cancellationToken)
                        .ConfigureAwait(false);
                }
                catch (Exception)
                {
                    // Listening is best-effort: a failed socket is reported by the next write.
                }
            }
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing)
            {
                CancellationTokenSource cts = this.pushEventsCts;
                this.pushEventsCts = null;

                if (cts != null)
                {
                    // Cancelling the listener's receive aborts the socket, which would cut off a close handshake that is still under way.
                    if (this.closing is { IsCompleted: false } close)
                    {
                        _ = close.ContinueWith(_ => StopListening(cts), TaskScheduler.Default);
                    }
                    else
                    {
                        StopListening(cts);
                    }
                }
            }

            base.Dispose(disposing);

            static void StopListening(CancellationTokenSource cts)
            {
                cts.Cancel();
                cts.Dispose();
            }
        }
#endif

        public override long Length => throw new NotImplementedException();

        public override long Position
        {
            get => throw new NotImplementedException();
            set => throw new NotImplementedException();
        }

        public override long Seek(long offset, SeekOrigin origin)
        {
            throw new NotImplementedException();
        }

        public override void SetLength(long value)
        {
            throw new NotImplementedException();
        }

        public override void Write(byte[] buffer, int offset, int count)
        {
            this.WriteAsync(buffer, offset, count, CancellationToken.None).Wait();
        }

        public override Task WriteAsync(byte[] buffer, int offset, int count, CancellationToken cancellationToken)
        {
            ArraySegment<byte> data = new ArraySegment<byte>(buffer, offset, count);
            return this.ws.SendAsync(data, WebSocketMessageType.Binary, true, cancellationToken);
        }

#if NETSTANDARD2_1 || NETCOREAPP2_1_OR_GREATER
        public override ValueTask WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken cancellationToken = default)
        {
            return this.ws.SendAsync(buffer, WebSocketMessageType.Binary, true, cancellationToken);
        }
#endif

        public override void Flush()
        {
            // do nothing
        }

        public override int Read(byte[] buffer, int offset, int count)
        {
            throw new NotImplementedException();
        }

        public Task Close(CancellationToken cancellationToken)
        {
            return this.CloseWith(WebSocketCloseStatus.NormalClosure, cancellationToken);
        }

        internal Task EndRecording(CancellationToken cancellationToken)
        {
            return this.CloseWith((WebSocketCloseStatus)GatewayPushCloseCodes.RecordingEnded, cancellationToken);
        }

        private Task CloseWith(WebSocketCloseStatus closeStatus, CancellationToken cancellationToken)
        {
            Task close = this.ws.CloseAsync(closeStatus, string.Empty, cancellationToken);
#if NET10_0_OR_GREATER
            this.closing = close;
#endif
            return close;
        }
    }
}
