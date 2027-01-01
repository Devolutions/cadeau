using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    public sealed class XmfRecorderHandle : SafeHandleZeroOrMinusOneIsInvalid
    {
        private XmfRecorderHandle() : base(ownsHandle: true) { }

        protected override bool ReleaseHandle()
        {
            Ffi.Free(this.handle);
            return true;
        }

        internal static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRecorder_New")]
            internal static extern XmfRecorderHandle New();

            [DllImport(Lib, EntryPoint = "XmfRecorder_Free")]
            internal static extern void Free(IntPtr ffh);
        }
    }

    /// <summary>Codec of a recording. It also chooses the format of the file.</summary>
    public enum XmfRecorderCodec : uint
    {
        /// <summary>VP8 in WebM. This is the default.</summary>
        Vp8 = 0,

        /// <summary>
        /// VP9 in WebM. For the same quality setting, the picture is better than with VP8, and text stays readable when the
        /// whole screen changes. For this, the recorder can exceed the bitrate for a while. The file is smaller or larger
        /// than with VP8, depending on what the screen shows. VP9 takes more processor time and memory.
        /// </summary>
        Vp9 = 1,

        /// <summary>
        /// AV1 in WebM. It is made for screens: text stays sharp at a low bitrate. It takes more processor time than VP8, mostly
        /// when the whole screen changes, and old devices cannot play it.
        /// </summary>
        Av1 = 2,

        /// <summary>
        /// H.264 in MP4, which nearly all devices and programs can play. The file name should end with ".mp4".
        /// The size is at least 16x16, and at most 36864 blocks of 16x16 pixels, for example 4096x2304. An odd width or height
        /// is rounded up: the last column or row is there twice. The sound is in Opus, as in WebM:
        /// old Apple devices play the pictures without it. In a live stream with sound or events, a picture is only there with the
        /// next one: a still one comes again after 200 ms, and then every 200 ms with sound, when the application calls
        /// <see cref="XmfRecorder.Timeout"/> or gives sound.
        /// <see cref="XmfRecorder.Init"/> fails with an encryption key. With <see cref="XmfRecorderResizeMode.Follow"/>, a file whose
        /// size changes may not play on Apple devices. <see cref="XmfRecorder.SetCuesFirst"/> has no effect.
        /// A file has at most 67 million pictures: 25 days at 30 per second, or 77 days at 10. The next ones are not recorded, and
        /// <see cref="XmfRecorder.Error"/> tells it. WebM has no such limit.
        /// </summary>
        H264 = 3,
    }

    /// <summary>How many samples the colors of a recording have.</summary>
    public enum XmfRecorderChroma : uint
    {
        /// <summary>4:2:0, which has one color for 2x2 pixels. All players support it. This is the default.</summary>
        I420 = 0,

        /// <summary>
        /// 4:4:4, which has one color for each pixel: small colored text stays sharp and keeps its color. Only for
        /// <see cref="XmfRecorderCodec.Vp9"/>. Players decode it in software, since hardware decoders do not support it.
        /// Chromium and FFmpeg can play it, but Safari probably cannot. Recording takes about 35 to 70 % more processor time, and
        /// the file is often 15 to 25 % larger.
        /// </summary>
        I444 = 1,
    }

    /// <summary>What a recording does when the size of the frames changes.</summary>
    public enum XmfRecorderResizeMode : uint
    {
        /// <summary>
        /// The size of the recording stays the same. Larger frames are ignored, and smaller ones replace the top left corner
        /// of the picture. This is the default.
        /// </summary>
        Keep = 0,

        /// <summary>
        /// The recording takes the size of the frames, rounded up to even numbers. Each change adds a key frame. Chromium and
        /// FFmpeg can play such files, but a conversion can scale the whole video to the size of the first frame.
        /// </summary>
        Follow = 1,
    }

    /// <summary>Why nothing more is recorded. More values can come later.</summary>
    public enum XmfRecorderError : uint
    {
        /// <summary>The recording did not fail.</summary>
        None = 0,

        /// <summary>There is no space left on the disk, or for this user.</summary>
        DiskFull = 1,

        /// <summary>The file or the buffer cannot be written, for another reason.</summary>
        Write = 2,

        /// <summary>
        /// The file has the largest size of its disk, or the highest number of pictures of MP4. Another file can go on.
        /// </summary>
        FileLimit = 3,
    }

    /// <summary>Format of the samples of sound. The channels are interleaved.</summary>
    public enum XmfRecorderAudioFormat : uint
    {
        /// <summary>No sound. This is the default.</summary>
        None = 0,

        /// <summary>Signed integers of 16 bits.</summary>
        S16 = 1,

        /// <summary>Floating point numbers of 32 bits, from -1 to 1.</summary>
        F32 = 2,
    }

    public class XmfRecorder : IDisposable
    {
        private readonly XmfRecorderHandle h;

        private readonly object gate = new();

        private bool disposed;

        private class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRecorder_Init")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool Init(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_Uninit")]
            public static extern void Uninit(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_GetError")]
            public static extern uint GetError(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetFileName")]
            public static extern void SetFileName(XmfRecorderHandle ffh, [MarshalAs(UnmanagedType.LPStr)] string filename);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetBipBuffer")]
            public static extern void SetBipBuffer(XmfRecorderHandle ffh, IntPtr bb);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetFrameSize")]
            public static extern void SetFrameSize(XmfRecorderHandle ffh, uint frameWidth, uint frameHeight);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetCodec")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetCodec(XmfRecorderHandle ffh, uint codec);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetChromaFormat")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool SetChromaFormat(XmfRecorderHandle ffh, uint format);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetResizeMode")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool SetResizeMode(XmfRecorderHandle ffh, uint mode);

            [DllImport(Lib, EntryPoint = "XmfRecorder_GetFrameRate")]
            public static extern uint GetFrameRate(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetFrameRate")]
            public static extern void SetFrameRate(XmfRecorderHandle ffh, uint frameRate);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetVideoQuality")]
            public static extern uint SetVideoQuality(XmfRecorderHandle ffh,
                uint videoQuality);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetKeyFrameInterval")]
            public static extern void SetKeyFrameInterval(XmfRecorderHandle ffh, uint interval);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetMaxFrameInterval")]
            public static extern void SetMaxFrameInterval(XmfRecorderHandle ffh, uint interval);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetCuesFirst")]
            public static extern void SetCuesFirst(XmfRecorderHandle ffh, [MarshalAs(UnmanagedType.I1)] bool enabled);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetAudioFormat")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool SetAudioFormat(XmfRecorderHandle ffh, uint format, uint sampleRate, uint channels);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetAudioBitRate")]
            public static extern void SetAudioBitRate(XmfRecorderHandle ffh, uint bitRate);

            [DllImport(Lib, EntryPoint = "XmfRecorder_UpdateAudio")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool UpdateAudio(XmfRecorderHandle ffh, IntPtr samples, uint frameCount, ulong time);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetEventsEnabled")]
            public static extern void SetEventsEnabled(XmfRecorderHandle ffh, [MarshalAs(UnmanagedType.I1)] bool enabled);

            [DllImport(Lib, EntryPoint = "XmfRecorder_AddEvent")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool AddEvent(XmfRecorderHandle ffh, byte[] kind, byte[] text, ulong time);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetTag")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool SetTag(XmfRecorderHandle ffh, byte[] name, byte[] value);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetEncryptionKey")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool SetEncryptionKey(XmfRecorderHandle ffh, byte[] key, byte[] keyId, uint keyIdSize);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetSigningKey")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool SetSigningKey(XmfRecorderHandle ffh, byte[] key);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetCurrentTime")]
            public static extern void SetCurrentTime(XmfRecorderHandle ffh,
                ulong currentTime);

            [DllImport(Lib, EntryPoint = "XmfRecorder_GetCurrentTime")]
            public static extern ulong GetCurrentTime(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_GetTimeout")]
            public static extern uint GetTimeout(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_Timeout")]
            public static extern void Timeout(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_UpdateFrame")]
            public static extern void UpdateFrame(XmfRecorderHandle ffh,
                IntPtr buffer, uint updateX, uint updateY,
                uint updateWidth, uint updateHeight, uint surfaceStep);
        }

        public XmfRecorderHandle Handle => this.h;

        public XmfRecorder()
        {
            this.h = XmfRecorderHandle.Ffi.New() ?? throw new InvalidOperationException("Failed to create XmfRecorderHandle");

            if (this.h.IsInvalid)
            {
                throw new InvalidOperationException("Invalid XmfRecorderHandle");
            }
        }

        private XmfRecorder(XmfRecorderHandle handle)
        {
            this.h = handle;
        }

        public static bool TryCreate(out XmfRecorder recorder)
        {
            recorder = null;

            XmfRecorderHandle handle;

            try
            {
                handle = XmfRecorderHandle.Ffi.New();
            }
            catch
            {
                return false;
            }

            if (handle == null || handle.IsInvalid)
            {
                handle?.Dispose();
                return false;
            }

            recorder = new XmfRecorder(handle);
            return true;
        }

        public void Dispose()
        {
            if (this.disposed)
            {
                return;
            }

            this.disposed = true;

            lock (this.gate)
            {
                try
                {
                    if (!this.h.IsInvalid)
                    {
                        Ffi.Uninit(this.h);
                    }
                }
                catch
                {
                    // miam
                }
            }

            this.h.Dispose();
            GC.SuppressFinalize(this);
        }

        public bool Init() => Call(Ffi.Init);

        public void Uninit() => Call(Ffi.Uninit);

        /// <summary>
        /// Tells whether the recording failed, for example because the disk is full. No other member tells it.
        /// </summary>
        /// <remarks>
        /// <para>
        /// Read this regularly while recording, such as after each frame, and not only at the end: once the recording failed,
        /// nothing more is recorded, even if there is space again.
        /// </para>
        /// <para>
        /// Read it also after <see cref="Uninit"/>, which writes the end of the file, and before <see cref="Dispose"/>. The error
        /// stays until another recording starts.
        /// </para>
        /// <para>
        /// What was recorded before the error can be read. To go on, call <see cref="Uninit"/>, then <see cref="SetFileName"/>
        /// with another name, since the same one would replace the file, and <see cref="Init"/>.
        /// </para>
        /// <para>
        /// An error can come up to a second after the picture that it concerns. Pictures that the codec cannot encode, for example
        /// because of their size, are not errors here: the recording goes on after them.
        /// </para>
        /// </remarks>
        public XmfRecorderError Error => (XmfRecorderError)Call(Ffi.GetError);

        public void SetFileName(string filename) => Call(h => Ffi.SetFileName(h, filename));

        [Obsolete("Use SetBipBuffer with XmfBipBuffer instead")]
        public void SetBipBuffer(IntPtr bb) => Call(h => Ffi.SetBipBuffer(h, bb));

        public void SetBipBuffer(XmfBipBuffer bb) => Call(h => Ffi.SetBipBuffer(h, bb.Handle.DangerousGetHandle()));

        /// <summary>
        /// Changes the size of the frames that <see cref="UpdateFrame"/> receives. It can change during a recording: see
        /// <see cref="SetResizeMode"/>.
        /// </summary>
        public void SetFrameSize(uint frameWidth, uint frameHeight) => Call(h => Ffi.SetFrameSize(h, frameWidth, frameHeight));

        /// <summary>
        /// Changes what the next recording does when the size of the frames changes. A recording in progress keeps its own mode.
        /// </summary>
        /// <remarks>
        /// With <see cref="XmfRecorderResizeMode.Follow"/>, each new size costs a key frame, which takes more time and space than
        /// other frames. While the user drags the border of a window, wait until its size is stable for a moment.
        /// </remarks>
        /// <returns>False if the native library does not have this mode. The current one then stays.</returns>
        public bool SetResizeMode(XmfRecorderResizeMode mode) => Call(h => Ffi.SetResizeMode(h, (uint)mode));

        /// <summary>
        /// Changes the codec of the next recording. A recording in progress keeps its own. With VP9, prefer an even width and
        /// height: some hardware decoders refuse odd sizes, and players then use more processor time, or cannot play the file.
        /// With AV1, frames with many changes use up to 4 threads, but at most half of the processors.
        /// </summary>
        /// <returns>False if the native library cannot record with this codec. The current one then stays.</returns>
        public bool SetCodec(XmfRecorderCodec codec) => Call(h => Ffi.SetCodec(h, (uint)codec));

        /// <summary>
        /// Changes how many samples the colors of the next recording have. A recording in progress keeps its own format.
        /// <see cref="Init"/> fails if the codec does not support the format.
        /// </summary>
        /// <returns>False if the native library does not have this format. The current one then stays.</returns>
        public bool SetChromaFormat(XmfRecorderChroma format) => Call(h => Ffi.SetChromaFormat(h, (uint)format));

        public uint GetFrameRate() => Call(Ffi.GetFrameRate);


        public void SetFrameRate(uint frameRate) => Call(h => Ffi.SetFrameRate(h, frameRate));

        public void SetVideoQuality(uint videoQuality) => Call(h => Ffi.SetVideoQuality(h, videoQuality));

        /// <summary>
        /// Changes the longest time between key frames, for the next recording. A shorter time makes seeking faster, and the
        /// file larger.
        /// </summary>
        /// <param name="interval">Time in milliseconds. 0 is the default, which depends on the number of frames.</param>
        public void SetKeyFrameInterval(uint interval) => Call(h => Ffi.SetKeyFrameInterval(h, interval));

        /// <summary>
        /// Records the picture again when it stays longer than this, for the next recording. This is for live recordings:
        /// without it, viewers receive nothing while the screen does not change, and a web page with Media Source can have holes.
        /// </summary>
        /// <remarks>
        /// The recorder can only do this when it is called. While the screen does not change, call <see cref="Timeout"/> as often
        /// as <see cref="GetTimeout"/> tells. The file is larger. With sound, the picture is already recorded again each second.
        /// </remarks>
        /// <param name="interval">
        /// Time in milliseconds, for example 1000. 0 is the default: never. More than 10000 is the same as 10000.
        /// </param>
        public void SetMaxFrameInterval(uint interval) => Call(h => Ffi.SetMaxFrameInterval(h, interval));

        /// <summary>
        /// Chooses whether the next file has the index of its key frames at the start, instead of the end. Players can then seek
        /// as soon as they have the start of the file, for instance over HTTP. The file has 32 KB more.
        /// </summary>
        /// <param name="enabled">The default is false. This has no effect with a buffer.</param>
        /// <remarks>Use it with <see cref="SetKeyFrameInterval"/>, since a player can only seek to key frames.</remarks>
        public void SetCuesFirst(bool enabled) => Call(h => Ffi.SetCuesFirst(h, enabled));

        /// <summary>
        /// Gives a track of sound to the next recording, which is encoded with Opus. A recording in progress keeps its own
        /// format. With sound, and always in MP4, each picture has the time when the recorder received it. In WebM without
        /// sound, pictures can be recorded a little earlier, or much earlier after a still screen.
        /// </summary>
        /// <param name="format">The other values are ignored with <see cref="XmfRecorderAudioFormat.None"/>.</param>
        /// <param name="sampleRate">From 8000 to 192000 Hz.</param>
        /// <param name="channels">1 or 2.</param>
        /// <returns>False if this is not supported. The format then stays the same.</returns>
        public bool SetAudioFormat(XmfRecorderAudioFormat format, uint sampleRate, uint channels) =>
            Call(h => Ffi.SetAudioFormat(h, (uint)format, sampleRate, channels));

        /// <summary>Changes the bitrate of the sound for the next recording.</summary>
        /// <param name="bitRate">In bits per second. 0 is the default: 32000 for each channel.</param>
        public void SetAudioBitRate(uint bitRate) => Call(h => Ffi.SetAudioBitRate(h, bitRate));

        /// <summary>
        /// Records sound, in the format given to <see cref="SetAudioFormat"/>. Call it within a second: pictures wait for the
        /// sound before them, but not longer. Without sound for one second, there is silence instead, and sound that comes later
        /// for this time is lost. So nothing more is needed when the device stops or has nothing to play, but call
        /// <see cref="Timeout"/> regularly, as <see cref="GetTimeout"/> tells.
        /// </summary>
        /// <param name="samples">Must contain <paramref name="frameCount"/> samples of each channel.</param>
        /// <param name="frameCount">Number of samples of each channel.</param>
        /// <param name="time">Time of the first sample, in milliseconds, on the clock of <see cref="GetCurrentTime"/>.</param>
        /// <returns>
        /// False if this sound is not recorded: there is no recording in progress, it failed, it has another format, or the
        /// sound ends more than one second after the current time.
        /// </returns>
        /// <remarks>
        /// Another thread can call this, but it can wait for as long as the encoding of a picture.
        /// </remarks>
        public bool UpdateAudio(IntPtr samples, uint frameCount, ulong time) =>
            Call(h => Ffi.UpdateAudio(h, samples, frameCount, time));

        /// <summary>
        /// Gives a track of events to the next recording, for <see cref="AddEvent"/>. A recording in progress does not change.
        /// With events, each picture has the time when the recorder received it, as with sound. With
        /// <see cref="XmfRecorderCodec.H264"/>, a recording that had no event has no such track.
        /// </summary>
        public void SetEventsEnabled(bool enabled) => Call(h => Ffi.SetEventsEnabled(h, enabled));

        /// <summary>
        /// Records something that happens, such as a change of window, so that it can be found later with
        /// <see cref="XmfWebMReader"/>. Call <see cref="Timeout"/> regularly, as <see cref="GetTimeout"/> tells, so that the
        /// events are soon in the file, even if the screen does not change.
        /// </summary>
        /// <param name="kind">
        /// One line, not empty. The list is free: prefer "window", "login", "command" and "alert" for what they mean.
        /// </param>
        /// <param name="text">
        /// For several values, prefer JSON on one line. A text with blank lines or "--&gt;" is stored exactly, but a program that
        /// exports the track to a .vtt file may split it, or make a false entry of it.
        /// </param>
        /// <param name="time">
        /// In milliseconds, on the clock of <see cref="GetCurrentTime"/>. An event that is older than what is already in the file
        /// is right after it.
        /// </param>
        /// <returns>
        /// False if this event is not recorded: there is no recording in progress, it failed, it has no events, a text is null,
        /// contains a null character or has more than 65536 bytes in UTF-8, <paramref name="kind"/> is empty or has several
        /// lines, or the time is more than one second after the current one. Also if more than 1 MB of events wait for a frame.
        /// </returns>
        /// <remarks>
        /// Without <see cref="SetEncryptionKey"/>, the events are plain text in the file: anyone who has it can read them and search
        /// in them. Never record passwords, and note that the text of a command can contain one. Browsers play the file, but ignore the events.
        /// A finished WebM file has each event twice: also in a list at its end, so that a player finds them without reading the
        /// whole file. A program that changes the text of an event without making another file must change both.
        /// </remarks>
        public bool AddEvent(string kind, string text, ulong time)
        {
            byte[] kindBytes = ToText(kind);
            byte[] textBytes = ToText(text);
            return kindBytes != null && textBytes != null && Call(h => Ffi.AddEvent(h, kindBytes, textBytes, time));
        }

        /// <summary>
        /// Changes a tag of the next recordings, which tells what they are. The tags stay for all the recordings that follow,
        /// until they are changed. A recording in progress does not change. MP4 files have them too.
        /// </summary>
        /// <param name="name">
        /// Prefer the names of the list of Matroska where there is one, such as "TITLE", "COMMENT" and "DATE_RECORDED".
        /// Otherwise, prefer simple names in capitals, such as "USER", "COMPUTER" and "SESSION_ID".
        /// </param>
        /// <param name="value">Replaces the value of the tag with the same name. Null removes the tag.</param>
        /// <returns>
        /// False if nothing changes: the name is null, a text is empty, contains a null character or has more than 65536 bytes in
        /// UTF-8, or all the tags would have more than 1 MB.
        /// </returns>
        /// <remarks>
        /// The tags are plain text: anyone who has the file can read them, even when it is encrypted. They are before the first
        /// frame, so that a recording that is cut short has them. <see cref="XmfWebMReader.GetTags"/> reads them.
        /// </remarks>
        public bool SetTag(string name, string value)
        {
            byte[] nameBytes = ToText(name);
            byte[] valueBytes = ToText(value);
            bool isValid = nameBytes != null && (value == null || valueBytes != null);
            return isValid && Call(h => Ffi.SetTag(h, nameBytes, valueBytes));
        }

        /// <summary>
        /// Encrypts the video, the sound and the events of the next recordings with AES-128, in files and in live streams. A
        /// recording in progress does not change. Browsers can play such files with Clear Key, when the page gives them the key.
        ///
        /// After an error, no recording can start until this method returns true, so that nothing is written in clear.
        /// <see cref="Init"/> also returns false with a key and <see cref="XmfRecorderCodec.H264"/>, since MP4 files cannot be
        /// encrypted yet.
        /// </summary>
        /// <param name="key">16 bytes, or null to stop the encryption. Prefer a new random key for each recording, and keep it.</param>
        /// <param name="keyId">
        /// Tells which key it is, from 1 to 64 bytes. Anyone can read it in the file. Prefer a random GUID for each recording.
        /// </param>
        /// <returns>False if an argument does not have the right size, or if the native library has no encryption.</returns>
        /// <remarks>
        /// The tags, and the times and sizes of the frames, are not encrypted. Put what must stay secret in events, not in tags.
        /// The size of the frames of video tells how much the screen changes. The sound has a constant bitrate, so that it does
        /// not tell when somebody speaks. The native library erases its copy of the key from the memory, but not this one.
        /// </remarks>
        public bool SetEncryptionKey(byte[] key, byte[] keyId)
        {
            // Without an ID, the native function fails, and refuses the next recordings.
            byte[] id = key == null || key.Length == XmfWebMEncryption.KeySize ? keyId : null;
            byte[] anyKey = key == null || key.Length == XmfWebMEncryption.KeySize ? key : new byte[XmfWebMEncryption.KeySize];
            return Call(h => Ffi.SetEncryptionKey(h, anyKey, id, (uint)(id?.Length ?? 0)));
        }

        /// <summary>
        /// Signs the next recordings with Ed25519, in files and in live streams, so that <see cref="XmfWebMSignature.Check"/> can tell
        /// whether somebody changed them. A recording in progress does not change.
        ///
        /// There is a signature every 10 seconds, and one at the end. After an error, no recording can start until this method
        /// returns true, so that none is without its signatures. <see cref="Init"/> also returns false with a key and
        /// <see cref="XmfRecorderCodec.H264"/>, since MP4 files cannot be signed.
        /// </summary>
        /// <param name="key">
        /// Private key of 32 random bytes, or null to stop the signatures. <see cref="XmfWebMSignature.GetPublicKey"/> gives the
        /// public key.
        /// </param>
        /// <returns>False if the native library has no signatures.</returns>
        /// <exception cref="ArgumentException">The key does not have 32 bytes. The setting does not change then.</exception>
        public bool SetSigningKey(byte[] key)
        {
            if (key != null)
            {
                XmfWebMSignature.CheckKey(key, nameof(key));
            }

            return Call(h => Ffi.SetSigningKey(h, key));
        }

        /// <summary>Returns a null-terminated text, or null if this is not possible.</summary>
        private static byte[] ToText(string text)
        {
            return text == null || text.IndexOf('\0') >= 0 ? null : Encoding.UTF8.GetBytes(text + "\0");
        }

        public void SetCurrentTime(ulong currentTime) => Call(h => Ffi.SetCurrentTime(h, currentTime));

        public ulong GetCurrentTime() => Call(Ffi.GetCurrentTime);

        public uint GetTimeout() => Call(Ffi.GetTimeout);

        public void Timeout() => Call(Ffi.Timeout);

        public void UpdateFrame(IntPtr buffer, uint updateX, uint updateY,
                uint updateWidth, uint updateHeight, uint surfaceStep) => 
            Call(h => Ffi.UpdateFrame(h, buffer, updateX, updateY, updateWidth, updateHeight, surfaceStep));

        private T Call<T>(Func<XmfRecorderHandle, T> func)
        {
            this.CheckDisposed();

            lock (this.gate)
            {
                return func(this.h);
            }
        }

        private void Call(Action<XmfRecorderHandle> action)
        {
            this.CheckDisposed();

            lock (this.gate)
            {
                action(this.h);
            }
        }

        private void CheckDisposed()
        {
            if (this.disposed)
            {
                throw new ObjectDisposedException(nameof(XmfRecorder));
            }
        }
    }
}
