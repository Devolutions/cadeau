#nullable enable

using System;
using System.IO;
using System.Net.WebSockets;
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
                WebSocketReceiveResult result = await socket.ReceiveAsync(new ArraySegment<byte>(buffer), cancellationToken)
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

                if (!tooLarge && TryParseViewers(message.GetBuffer(), (int)message.Length, out int count))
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
        /// <remarks>
        /// Parsed by hand because <c>System.Text.Json</c> is not part of .NET Standard and Cadeau takes no package dependency.
        /// </remarks>
        internal static bool TryParseViewers(byte[] message, int length, out int count)
        {
            count = 0;
            int position = 0;
            bool isViewers = false;
            int? viewers = null;

            if (!TryConsume(message, length, ref position, '{'))
            {
                return false;
            }

            if (!TryConsume(message, length, ref position, '}'))
            {
                while (true)
                {
                    SkipWhitespace(message, length, ref position);
                    int keyStart = position;
                    if (!TrySkipString(message, length, ref position))
                    {
                        return false;
                    }

                    int keyLength = position - keyStart;

                    if (!TryConsume(message, length, ref position, ':'))
                    {
                        return false;
                    }

                    SkipWhitespace(message, length, ref position);
                    int valueStart = position;
                    if (!TrySkipValue(message, length, ref position))
                    {
                        return false;
                    }

                    int valueLength = position - valueStart;

                    if (Matches(message, keyStart, keyLength, "\"kind\""))
                    {
                        isViewers = Matches(message, valueStart, valueLength, "\"viewers\"");
                    }
                    else if (Matches(message, keyStart, keyLength, "\"count\""))
                    {
                        viewers = ParseCount(message, valueStart, valueLength);
                    }

                    if (TryConsume(message, length, ref position, ','))
                    {
                        continue;
                    }

                    if (!TryConsume(message, length, ref position, '}'))
                    {
                        return false;
                    }

                    break;
                }
            }

            SkipWhitespace(message, length, ref position);

            if (position != length || !isViewers || viewers is null)
            {
                return false;
            }

            count = viewers.Value;
            return true;
        }

        private static void SkipWhitespace(byte[] message, int length, ref int position)
        {
            while (position < length && message[position] is (byte)' ' or (byte)'\t' or (byte)'\n' or (byte)'\r')
            {
                position++;
            }
        }

        private static bool TryConsume(byte[] message, int length, ref int position, char expected)
        {
            SkipWhitespace(message, length, ref position);

            if (position >= length || message[position] != (byte)expected)
            {
                return false;
            }

            position++;
            return true;
        }

        private static bool TrySkipString(byte[] message, int length, ref int position)
        {
            if (position >= length || message[position] != (byte)'"')
            {
                return false;
            }

            position++;

            while (position < length)
            {
                byte current = message[position];

                if (current == (byte)'\\')
                {
                    position += 2;
                    continue;
                }

                position++;

                if (current == (byte)'"')
                {
                    return true;
                }
            }

            return false;
        }

        private static bool TrySkipValue(byte[] message, int length, ref int position)
        {
            if (position >= length)
            {
                return false;
            }

            if (message[position] == (byte)'"')
            {
                return TrySkipString(message, length, ref position);
            }

            if (message[position] is (byte)'{' or (byte)'[')
            {
                int depth = 0;

                while (position < length)
                {
                    byte current = message[position];

                    if (current == (byte)'"')
                    {
                        if (!TrySkipString(message, length, ref position))
                        {
                            return false;
                        }

                        continue;
                    }

                    position++;

                    if (current is (byte)'{' or (byte)'[')
                    {
                        depth++;
                    }
                    else if (current is (byte)'}' or (byte)']' && --depth == 0)
                    {
                        return true;
                    }
                }

                return false;
            }

            int start = position;

            while (position < length && message[position] is not ((byte)',' or (byte)'}' or (byte)']' or (byte)' ' or (byte)'\t' or (byte)'\n' or (byte)'\r'))
            {
                position++;
            }

            return position > start;
        }

        private static bool Matches(byte[] message, int start, int length, string expected)
        {
            if (length != expected.Length)
            {
                return false;
            }

            for (int i = 0; i < length; i++)
            {
                if (message[start + i] != (byte)expected[i])
                {
                    return false;
                }
            }

            return true;
        }

        private static int? ParseCount(byte[] message, int start, int length)
        {
            // Ten digits is the longest an Int32 gets; a leading zero is not a JSON number.
            if (length is < 1 or > 10 || (length > 1 && message[start] == (byte)'0'))
            {
                return null;
            }

            long value = 0;

            for (int i = 0; i < length; i++)
            {
                int digit = message[start + i] - (byte)'0';

                if (digit is < 0 or > 9)
                {
                    return null;
                }

                value = (value * 10) + digit;
            }

            if (value > int.MaxValue)
            {
                return null;
            }

            return (int)value;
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
