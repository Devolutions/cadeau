using System;
using System.Net;
using System.Net.WebSockets;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;

#if NETSTANDARD2_1 || NETCOREAPP2_1_OR_GREATER
using System.Net.Security;
using System.Security.Cryptography.X509Certificates;
#endif

namespace Devolutions.Cadeau
{
    internal class DucStreamerV3Backend : BaseDucStreamerBackend
    {
        internal TimeSpan ConnectTimeout { get; set; } = TimeSpan.FromSeconds(5);

        internal override uint DucVersion => 3;

        internal override bool KeepAlives => false;

        internal IWebProxy Proxy { get; set; } = null;

        internal OnValidateCertificate OnValidateCertificate { get; set; }

#if NET10_0_OR_GREATER
        internal OnViewersChanged OnViewersChanged { get; set; }
#endif

        public override bool IsRawData => true;

        public async Task ConnectAsync(Uri destination, CancellationToken cancellationToken = default)
        {
            ClientWebSocket webSocket = this.CreateWebSocket();

            using CancellationTokenSource timeout = new CancellationTokenSource(this.ConnectTimeout);
            using CancellationTokenSource linkedCts = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken, timeout.Token);
            await webSocket.ConnectAsync(destination, linkedCts.Token);
            this.Stream = this.CreateStream(webSocket);
        }

        public override bool Connect(Uri destination)
        {
            bool success = true;

            try
            {
                ClientWebSocket webSocket = this.CreateWebSocket();
                webSocket.ConnectAsync(destination, CancellationToken.None).Wait(this.ConnectTimeout);
                this.Stream = this.CreateStream(webSocket);
            }
            catch (Exception e)
            {
                this.OnError?.Invoke(e);
                success = false;
            }

            return success;
        }

        public override Task Disconnect(CancellationToken token)
        {
            if (this.Stream is XmfWsStream wsStream)
            {
                return wsStream.Close(token);
            }

            return base.Disconnect(token);
        }

        public override Task EndRecording(CancellationToken token)
        {
            if (this.Stream is XmfWsStream wsStream)
            {
                return wsStream.EndRecording(token);
            }

            return base.EndRecording(token);
        }

        public override bool SendPayload(DateTime timestamp, IntPtr payload, int length)
        {
            if (payload == IntPtr.Zero || length <= 0)
            {
                return false;
            }

            byte[] buffer = new byte[length];
            Marshal.Copy(payload, buffer, 0, length);
            return this.SendRawData(buffer, 0, length);
        }

        public override bool SendPayload(DateTime timestamp, byte[] payload) => this.SendRawData(payload, 0, payload.Length);

        public override Task SendRawDataAsync(byte[] buffer, int offset, int count)
        {
            if (!this.Connected)
            {
                throw new InvalidOperationException("stream is not connected");
            }

            return this.Stream?.WriteAsync(buffer, offset, count);
        }

        public override bool SendRawData(byte[] buffer, int offset, int count)
        {
            if (!this.Connected)
            {
                return false;
            }

            try
            {
                this.Stream?.Write(buffer, offset, count);
            }
            catch (Exception e)
            {
                this.OnError?.Invoke(e);
                return false;
            }

            return true;
        }

#if NETSTANDARD2_1 || NETCOREAPP2_1_OR_GREATER
        public async Task WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken cancellationToken = default)
        {
            await this.Stream.WriteAsync(buffer, cancellationToken);
        }
#endif

        private XmfWsStream CreateStream(ClientWebSocket webSocket)
        {
            XmfWsStream stream = new XmfWsStream(webSocket);

#if NET10_0_OR_GREATER
            if (this.OnViewersChanged != null)
            {
                stream.ListenForPushEvents(this.OnViewersChanged);
            }
#endif

            return stream;
        }

        private ClientWebSocket CreateWebSocket()
        {
            ClientWebSocket webSocket = new ClientWebSocket();
            webSocket.Options.UseDefaultCredentials = false;

#if NET10_0_OR_GREATER
            if (this.OnViewersChanged != null)
            {
                webSocket.Options.AddSubProtocol(GatewayPushEvents.ProtocolV2);
            }
#endif

#if NETSTANDARD2_1 || NETCOREAPP2_1_OR_GREATER
            bool CertificateValidationCallback(object sender, X509Certificate certificate, X509Chain chain, SslPolicyErrors sslPolicyErrors) =>
                this.OnValidateCertificate?.Invoke(sender, certificate, chain, sslPolicyErrors) ?? sslPolicyErrors == SslPolicyErrors.None;
            webSocket.Options.RemoteCertificateValidationCallback += CertificateValidationCallback;
#endif

            if (this.Proxy != null)
            {
                webSocket.Options.Proxy = this.Proxy;
            }

            return webSocket;
        }
    }
}
