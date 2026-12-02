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
                this.pushEventsCts?.Cancel();
                this.pushEventsCts?.Dispose();
                this.pushEventsCts = null;
            }

            base.Dispose(disposing);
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
            return this.ws.CloseAsync(WebSocketCloseStatus.NormalClosure, string.Empty, cancellationToken);
        }

        internal Task EndRecording(CancellationToken cancellationToken)
        {
            return this.ws.CloseAsync((WebSocketCloseStatus)GatewayPushCloseCodes.RecordingEnded, string.Empty, cancellationToken);
        }
    }
}
