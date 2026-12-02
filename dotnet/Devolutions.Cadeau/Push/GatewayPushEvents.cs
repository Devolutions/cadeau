#if NET10_0_OR_GREATER
#nullable enable

using System;
using System.IO;
using System.Net.WebSockets;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Called with the number of viewers that watch the recording live: once when the push connects,
    /// then every time the number changes.
    /// </summary>
    /// <remarks>
    /// Called on a thread-pool thread. Devolutions Gateway sends the number only when it has push events;
    /// an older Gateway never calls this.
    /// </remarks>
    public delegate void OnViewersChanged(int count);

    /// <summary>
    /// The push events Devolutions Gateway sends a producer that offers <see cref="ProtocolV2"/>:
    /// one WebSocket message per event, holding a JSON object whose <c>kind</c> names the event.
    /// </summary>
    internal static class GatewayPushEvents
    {
        // Must match the gateway's PUSH_PROTOCOL_V2 constant.
        internal const string ProtocolV2 = "jrec-push.v2";

        private const int MaxEventSize = 64 * 1024;

        /// <summary>
        /// Reads what Gateway sends until it closes the WebSocket, and tells the host about each viewers event.
        /// </summary>
        internal static async Task ReceiveUntilCloseAsync(
            ClientWebSocket socket,
            OnViewersChanged? onViewersChanged,
            CancellationToken cancellationToken)
        {
            byte[] buffer = new byte[256];
            using MemoryStream message = new();
            bool tooLarge = false;

            while (true)
            {
                ValueWebSocketReceiveResult result = await socket.ReceiveAsync(buffer.AsMemory(), cancellationToken)
                    .ConfigureAwait(false);

                if (result.MessageType == WebSocketMessageType.Close)
                {
                    return;
                }

                if (message.Length + result.Count > MaxEventSize)
                {
                    tooLarge = true;
                }
                else
                {
                    message.Write(buffer, 0, result.Count);
                }

                if (!result.EndOfMessage)
                {
                    continue;
                }

                if (!tooLarge && TryParseViewers(message.GetBuffer().AsSpan(0, (int)message.Length), out int count))
                {
                    NotifyViewersChanged(onViewersChanged, count);
                }

                message.SetLength(0);
                tooLarge = false;
            }
        }

        /// <summary>
        /// Reads one message as a viewers event. Gateway adds kinds without a new subprotocol,
        /// so any other message is skipped rather than reported.
        /// </summary>
        internal static bool TryParseViewers(ReadOnlySpan<byte> message, out int count)
        {
            count = 0;

            try
            {
                Utf8JsonReader reader = new(message);
                if (!JsonDocument.TryParseValue(ref reader, out JsonDocument? document))
                {
                    return false;
                }

                using (document)
                {
                    JsonElement root = document.RootElement;

                    return root.ValueKind == JsonValueKind.Object
                        && root.TryGetProperty("kind", out JsonElement kind)
                        && kind.ValueKind == JsonValueKind.String
                        && kind.ValueEquals("viewers")
                        && root.TryGetProperty("count", out JsonElement countElement)
                        && countElement.ValueKind == JsonValueKind.Number
                        && countElement.TryGetInt32(out count)
                        && count >= 0;
                }
            }
            catch (JsonException)
            {
                return false;
            }
        }

        private static void NotifyViewersChanged(OnViewersChanged? onViewersChanged, int count)
        {
            try
            {
                onViewersChanged?.Invoke(count);
            }
            catch (Exception ex)
            {
                DucPushLog.Warning("OnViewersChanged handler threw", ex);
            }
        }
    }
}

#endif
