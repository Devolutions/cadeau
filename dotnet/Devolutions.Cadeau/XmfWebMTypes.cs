using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    public enum XmfWebMError
    {
        None = 0,

        /// <summary>The file cannot be opened.</summary>
        Open = -1001,

        /// <summary>The file is not a WebM file, or it is damaged.</summary>
        InvalidFile = -1002,

        /// <summary>The file cannot be written.</summary>
        Write = -1003,

        /// <summary>The file ends in the middle of its headers. If it is still being written, try again later.</summary>
        IncompleteFile = -1004,

        /// <summary>The file cannot be read.</summary>
        Read = -1005,

        /// <summary>An argument is not valid.</summary>
        Argument = -1006,

        /// <summary>Internal error.</summary>
        Internal = -1007,

        /// <summary>The frame is older than the previous one of its track, or than the last picture.</summary>
        Order = -1008,

        /// <summary>There is nothing to write.</summary>
        NoFrame = -1009,

        /// <summary>Too many frames wait for one of another track. The next ones can still be written.</summary>
        TooMuchWaiting = -1010,

        /// <summary>The frame is compressed or encrypted. See <see cref="XmfWebMTrack.Encoding"/>.</summary>
        Encoded = -1011,

        /// <summary>There is nothing to copy.</summary>
        Nothing = -1012,

        /// <summary>The video tracks are too different to be joined.</summary>
        DifferentVideo = -1013,

        /// <summary>The audio tracks are too different to be joined.</summary>
        DifferentAudio = -1014,

        /// <summary>The file has no video.</summary>
        NoVideo = -1015,

        /// <summary>The key is not the one of the file.</summary>
        WrongKey = -1016,

        /// <summary>The files do not have the same key, or only one of them is encrypted.</summary>
        DifferentKey = -1017,

        /// <summary>The native library was built without this function.</summary>
        Unsupported = -1018,

        /// <summary>The output cannot have one of the video or audio tracks.</summary>
        Track = -1019,

        /// <summary>The application cancelled the work.</summary>
        Cancelled = -1020,

        /// <summary>
        /// An area is not black in the copy, some sound is not silent, or the list of the events has something else. The copy was removed.
        /// See <see cref="XmfRedactor"/>.
        /// </summary>
        NotHidden = -1021,

        /// <summary>
        /// The file is not signed, was changed or is damaged, or another key signed it. See <see cref="XmfWebMSignature"/>.
        /// </summary>
        Signature = -1022,

        /// <summary>
        /// The file has no room for the changes, or was not finished. A copy of it can be changed. See <see cref="XmfWebMChanges"/>.
        /// </summary>
        NoRoom = -1023,
    }

    public class XmfWebMException : IOException
    {
        public XmfWebMError Error { get; }

        public XmfWebMException(XmfWebMError error)
            : base($"WebM error: {error}")
        {
            this.Error = error;
        }

        internal static int Check(int result)
        {
            return result >= 0 ? result : throw new XmfWebMException((XmfWebMError)result);
        }
    }

    public enum XmfWebMTrackType : uint
    {
        Video = 1,
        Audio = 2,

        /// <summary>Text with times. See <see cref="XmfWebMCue"/>.</summary>
        Text = 3,
    }

    public enum XmfWebMCodec : uint
    {
        /// <summary>Another codec, named by <see cref="XmfWebMTrack.CodecId"/>.</summary>
        Other = 0,
        VP8 = 1,
        VP9 = 2,
        AV1 = 3,
        Opus = 4,
        Vorbis = 5,

        /// <summary>WebVTT text to show on the picture, for people who do not know the language.</summary>
        Subtitles = 6,

        /// <summary>WebVTT text to show on the picture, for people who cannot hear the sound.</summary>
        Captions = 7,

        /// <summary>WebVTT text that describes the picture, to be read aloud.</summary>
        Descriptions = 8,

        /// <summary>WebVTT text for programs, such as the events of a recording. Players do not show it.</summary>
        Metadata = 9,

        /// <summary>
        /// Frames with start codes, and with their parameter sets before the key frames. <see cref="XmfMp4Reader"/> has them, and
        /// <see cref="XmfWebMReader"/> for Matroska files (.mkv). They cannot be written to WebM files.
        /// </summary>
        H264 = 10,

        /// <summary>
        /// Subtitles of Matroska files (.mkv), in the format of SRT files: their frames only have text, with tags such as
        /// "&lt;i&gt;". They cannot be written to WebM files.
        /// </summary>
        Srt = 11,
    }

    /// <summary>Why the frames of a track cannot be read.</summary>
    public enum XmfWebMEncoding : uint
    {
        /// <summary>They can be read.</summary>
        None = 0,

        /// <summary>They are compressed, or stored in an unknown way. This is only possible in Matroska files.</summary>
        Compressed = 1,

        /// <summary>They are encrypted. <see cref="XmfWebMReader.AddKey"/> can give their key.</summary>
        Encrypted = 2,
    }

    /// <summary>Colors of a video track, as codes of ITU-T H.273 where 2 means unknown.</summary>
    /// <remarks>Set all of them, or none: with only some, Chrome and Edge can stop after the first picture.</remarks>
    public struct XmfWebMColors
    {
        public uint Primaries;

        public uint Transfer;

        public uint Matrix;

        /// <summary>Whether the colors use the full range, or null if it is unknown.</summary>
        public bool? IsFullRange;

        /// <summary>Those of <see cref="XmfRecorder"/>: BT.709 with the transfer function of sRGB, and the full range.</summary>
        public static XmfWebMColors Recorder => new XmfWebMColors { Primaries = 1, Transfer = 13, Matrix = 1, IsFullRange = true };
    }

    /// <summary>Settings of a track. Those that do not apply to it are 0 or null.</summary>
    public sealed class XmfWebMTrack
    {
        public XmfWebMTrackType Type { get; set; }

        public XmfWebMCodec Codec { get; set; }

        /// <summary>Name of the codec in the file, such as "V_VP8".</summary>
        public string CodecId { get; set; }

        /// <summary>
        /// Data that the decoder needs before the first frame, or null. To write, Opus and Vorbis need it, and it is made from the
        /// first frame for VP9 and AV1 when it is null.
        /// </summary>
        public byte[] CodecPrivate { get; set; }

        public string Name { get; set; }

        /// <summary>Language, such as "fr-CA" or "fre". Null usually means English.</summary>
        public string Language { get; set; }

        public uint Width { get; set; }

        public uint Height { get; set; }

        /// <summary>Width at which players show the pictures, or 0 if it is the same.</summary>
        public uint DisplayWidth { get; set; }

        /// <summary>Height at which players show the pictures, or 0 if it is the same.</summary>
        public uint DisplayHeight { get; set; }

        /// <summary>Colors, or null if they are unknown. Players then guess.</summary>
        public XmfWebMColors? Colors { get; set; }

        public uint Channels { get; set; }

        /// <summary>In Hz.</summary>
        public double SamplingFrequency { get; set; }

        /// <summary>Nanoseconds to remove from the start of the decoded sound.</summary>
        public ulong CodecDelay { get; set; }

        /// <summary>Nanoseconds to decode before the sound is right, after a seek.</summary>
        public ulong SeekPreRoll { get; set; }

        /// <summary>Nanoseconds between two frames, or 0 if this is not constant or unknown.</summary>
        public ulong DefaultDuration { get; set; }

        /// <summary>When this is not None, the frames of the track cannot be read, nor such a track written.</summary>
        public XmfWebMEncoding Encoding { get; set; }

        /// <summary>Whether the track is meant to be used.</summary>
        public bool IsEnabled { get; set; } = true;

        /// <summary>Whether players can choose this track by themselves.</summary>
        public bool IsDefault { get; set; } = true;

        /// <summary>Whether these are subtitles to show even when the user did not ask for them.</summary>
        public bool IsForced { get; set; }

        public bool IsInterlaced { get; set; }

        /// <summary>Whether the pictures have transparency: see <see cref="XmfWebMFrame.Alpha"/>.</summary>
        public bool IsTransparent { get; set; }

        internal XmfWebMTrackFlags Flags =>
            (this.IsEnabled ? 0 : XmfWebMTrackFlags.Disabled)
            | (this.IsDefault ? 0 : XmfWebMTrackFlags.NotDefault)
            | (this.IsForced ? XmfWebMTrackFlags.Forced : 0)
            | (this.IsInterlaced ? XmfWebMTrackFlags.Interlaced : 0)
            | (this.IsTransparent ? XmfWebMTrackFlags.Transparent : 0);

        internal static XmfWebMTrack From(in XmfWebMTrackInfo info)
        {
            bool hasColors = (info.ColorPrimaries | info.ColorTransfer | info.ColorMatrix | info.ColorRange) != 0;
            return new XmfWebMTrack
            {
                Type = (XmfWebMTrackType)info.Type,
                Codec = (XmfWebMCodec)info.Codec,
                CodecId = XmfWebMText.Read(info.CodecId),
                CodecPrivate = info.CodecPrivate == IntPtr.Zero ? null : XmfWebMText.ReadBytes(info.CodecPrivate, checked((int)info.CodecPrivateSize)),
                Name = XmfWebMText.Read(info.Name),
                Language = XmfWebMText.Read(info.Language),
                Width = info.Width,
                Height = info.Height,
                DisplayWidth = info.DisplayWidth,
                DisplayHeight = info.DisplayHeight,
                Colors = !hasColors ? (XmfWebMColors?)null : new XmfWebMColors
                {
                    Primaries = info.ColorPrimaries,
                    Transfer = info.ColorTransfer,
                    Matrix = info.ColorMatrix,
                    IsFullRange = info.ColorRange == 0 ? (bool?)null : info.ColorRange == 2,
                },
                Channels = info.Channels,
                SamplingFrequency = info.SamplingFrequency,
                CodecDelay = info.CodecDelay,
                SeekPreRoll = info.SeekPreRoll,
                DefaultDuration = info.DefaultDuration,
                Encoding = (XmfWebMEncoding)info.Encoding,
                IsEnabled = (info.Flags & XmfWebMTrackFlags.Disabled) == 0,
                IsDefault = (info.Flags & XmfWebMTrackFlags.NotDefault) == 0,
                IsForced = (info.Flags & XmfWebMTrackFlags.Forced) != 0,
                IsInterlaced = (info.Flags & XmfWebMTrackFlags.Interlaced) != 0,
                IsTransparent = (info.Flags & XmfWebMTrackFlags.Transparent) != 0,
            };
        }
    }

    /// <summary>Content of a frame of a text track.</summary>
    /// <remarks>
    /// In subtitles and captions, players take "&amp;" and "&lt;" as the start of WebVTT markup: write "&amp;amp;" and "&amp;lt;".
    /// </remarks>
    public sealed class XmfWebMCue
    {
        /// <summary>Name of the cue, usually empty.</summary>
        public string Identifier { get; private set; }

        /// <summary>WebVTT settings that place the text on the picture, such as "line:0", usually empty.</summary>
        public string Settings { get; private set; }

        public string Text { get; private set; }

        /// <summary>Reads the data of a frame. Returns null if it is not a cue.</summary>
        public static XmfWebMCue Parse(byte[] data)
        {
            string text = Encoding.UTF8.GetString(data ?? throw new ArgumentNullException(nameof(data)));
            string identifier = TakeLine(ref text);
            string settings = TakeLine(ref text);
            return settings == null ? null : new XmfWebMCue { Identifier = identifier, Settings = settings, Text = text };
        }

        private static string TakeLine(ref string text)
        {
            int end = text.IndexOfAny(new[] { '\r', '\n' });
            if (end < 0)
            {
                return null;
            }

            string line = text.Substring(0, end);
            bool hasTwoCharacters = text[end] == '\r' && end + 1 < text.Length && text[end + 1] == '\n';
            text = text.Substring(end + (hasTwoCharacters ? 2 : 1));
            return line;
        }
    }

    /// <summary>Named moment of a file, that players show as a mark to seek to. Times are in nanoseconds.</summary>
    public sealed class XmfWebMChapter
    {
        public ulong Start { get; set; }

        /// <summary>0 if the chapter ends where the next one starts.</summary>
        public ulong End { get; set; }

        public string Title { get; set; }

        /// <summary>Language of the title, such as "fr-CA" or "fre". Null means English.</summary>
        public string Language { get; set; }

        /// <summary>Name for programs, such as the identifier of an <see cref="XmfWebMCue"/>, or null.</summary>
        public string Id { get; set; }
    }

    /// <summary>Name and value about a file or a track.</summary>
    public sealed class XmfWebMTag
    {
        /// <summary>Number of the track, or 0 for the whole file.</summary>
        public uint Track { get; set; }

        /// <summary>
        /// Name, usually in capitals. Matroska defines some of them, such as "TITLE", "COMMENT" and "DATE_RECORDED".
        /// </summary>
        public string Name { get; set; }

        /// <summary>Value, or null if it is not a text.</summary>
        public string Value { get; set; }

        /// <summary>Value that is not a text, or null. A tag has either this or a text, and neither can be empty.</summary>
        public byte[] Data { get; set; }

        /// <summary>Language of the value, such as "fr-CA" or "fre", or null if it is unknown.</summary>
        public string Language { get; set; }

        /// <summary>Whether this is the original one of the tags with this name, and not a translation for example.</summary>
        public bool IsDefault { get; set; } = true;

        internal static XmfWebMTag From(in XmfWebMTagInfo info)
        {
            return new XmfWebMTag
            {
                Track = info.Track,
                Name = XmfWebMText.Read(info.Name),
                Value = XmfWebMText.Read(info.Value),
                Data = info.Data == IntPtr.Zero ? null : XmfWebMText.ReadBytes(info.Data, checked((int)info.DataSize)),
                Language = XmfWebMText.Read(info.Language),
                IsDefault = (info.Flags & 1) == 0,
            };
        }
    }

    /// <summary>File that is inside a Matroska file (.mkv), such as a cover or a font.</summary>
    /// <remarks>
    /// Do not trust what is here, since it comes from the file. The name can be a path, such as "..\..\program.exe": do not write to
    /// the path that it gives, choose a name instead.
    /// </remarks>
    public sealed class XmfWebMAttachment
    {
        /// <summary>Name of the file, or null.</summary>
        public string Name { get; set; }

        /// <summary>Type of the content, such as "image/png", or null. The content can be something else.</summary>
        public string MediaType { get; set; }

        /// <summary>Text about the file, or null.</summary>
        public string Description { get; set; }

        /// <summary>Bytes of the content.</summary>
        public ulong Size { get; set; }
    }

    internal static class XmfWebMText
    {
        public static byte[] ReadBytes(IntPtr data, int size)
        {
            byte[] bytes = new byte[size];
            Marshal.Copy(data, bytes, 0, size);
            return bytes;
        }

        // Marshal.PtrToStringUTF8 is not in .NET Standard 2.0.
        public static string Read(IntPtr text)
        {
            if (text == IntPtr.Zero)
            {
                return null;
            }

            int length = 0;
            while (Marshal.ReadByte(text, length) != 0)
            {
                length++;
            }

            return Encoding.UTF8.GetString(ReadBytes(text, length));
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct XmfWebMChapterInfo
    {
        public uint StructSize;
        public uint Reserved;
        public ulong Start;
        public ulong End;
        public IntPtr Title;
        public IntPtr Language;
        public IntPtr Id;
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct XmfWebMTagInfo
    {
        public uint StructSize;
        public uint Track;
        public IntPtr Name;
        public IntPtr Value;
        public IntPtr Language;
        public IntPtr Data;
        public UIntPtr DataSize;
        public uint Flags;
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct XmfWebMAttachmentInfo
    {
        public uint StructSize;
        public uint Reserved;
        public IntPtr Name;
        public IntPtr MediaType;
        public IntPtr Description;
        public ulong Size;
    }

    [Flags]
    internal enum XmfWebMTrackFlags : uint
    {
        Disabled = 1,
        NotDefault = 2,
        Forced = 4,
        Interlaced = 8,
        Transparent = 16,
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct XmfWebMTrackInfo
    {
        public uint StructSize;
        public uint Type;
        public uint Codec;
        public uint Width;
        public uint Height;
        public uint DisplayWidth;
        public uint DisplayHeight;
        public uint ColorPrimaries;
        public uint ColorTransfer;
        public uint ColorMatrix;
        public uint ColorRange;
        public uint Channels;
        public double SamplingFrequency;
        public ulong CodecDelay;
        public ulong SeekPreRoll;
        public ulong DefaultDuration;
        public IntPtr CodecPrivate;
        public UIntPtr CodecPrivateSize;
        public IntPtr CodecId;
        public IntPtr Name;
        public IntPtr Language;
        public uint Encoding;
        public XmfWebMTrackFlags Flags;
    }

    /// <summary>
    /// Encoded frame. Its data belongs to the reader, and is valid until the next call to it. Times are in nanoseconds.
    /// </summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfWebMFrame
    {
        internal uint StructSize;

        /// <summary>Number of the track: 1 for the first one of <see cref="XmfWebMReader.Tracks"/>.</summary>
        public uint Track;

        internal uint Flags;

        private uint reserved;

        public ulong Time;

        /// <summary>0 if it is unknown. Most files only have it for text.</summary>
        public ulong Duration;

        /// <summary>Nanoseconds to remove from the end of the decoded sound, or from its start if negative.</summary>
        public long DiscardPadding;

        public IntPtr Data;

        public UIntPtr Size;

        /// <summary>
        /// Transparency of a VP8 or VP9 picture, which <see cref="XmfVideoDecoder"/> uses, or zero if there is none. This is another
        /// packet of the same codec, whose Y plane is the alpha.
        /// </summary>
        public IntPtr Alpha;

        public UIntPtr AlphaSize;

        /// <summary>Whether decoding can start at this frame.</summary>
        public bool IsKeyFrame => (this.Flags & 1) != 0;

        /// <summary>Copies the data, which must still be valid.</summary>
        public byte[] ToArray()
        {
            byte[] data = new byte[checked((int)this.Size)];
            Marshal.Copy(this.Data, data, 0, data.Length);
            return data;
        }
    }
}
