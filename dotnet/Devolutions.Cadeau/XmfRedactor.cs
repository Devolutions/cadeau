using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace Devolutions.Cadeau
{
    /// <summary>What replaces the content of an area. Only black is for a secret.</summary>
    public enum XmfRedactStyle : uint
    {
        /// <summary>Nothing of the content stays.</summary>
        Black = 0,

        /// <summary>
        /// The content is blurred. This is not safe: a simple program found the right one of 5000 passwords each time.
        /// It is for how the picture looks, where the content is no secret. No picture is left out for it.
        /// </summary>
        BlurNotSafe = 1,

        /// <summary>The content becomes squares of 16 pixels. This is not safe either.</summary>
        SquaresNotSafe = 2,
    }

    /// <summary>Area to hide during a time. See <see cref="XmfRedactor.AddArea"/>.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfRedactArea
    {
        internal uint StructSize;

        /// <summary>Where areas have a part in common, black wins.</summary>
        public XmfRedactStyle Style;

        /// <summary>In pixels of the pictures, from the left.</summary>
        public uint X;

        /// <summary>In pixels of the pictures, from the top.</summary>
        public uint Y;

        public uint Width;

        public uint Height;

        /// <summary>
        /// Width of the pictures that the area is for, or 0 for the size that the file tells, which is the first one.
        /// </summary>
        /// <remarks>
        /// The size can change during a recording. Pictures of another size become entirely black during this time, since the area has
        /// no meaning there. When the size changes in the middle, add an area for each part of the time.
        /// </remarks>
        public uint PictureWidth;

        /// <summary>Height of the pictures that the area is for, or 0. See <see cref="PictureWidth"/>.</summary>
        public uint PictureHeight;

        /// <summary>In nanoseconds.</summary>
        public ulong Start;

        /// <summary>In nanoseconds. It can be <see cref="ulong.MaxValue"/>, for all the rest.</summary>
        public ulong End;
    }

    /// <summary>
    /// Hides parts of a finished recording in a copy: areas of the pictures, sound, texts and tags. This is for example for a password that was
    /// on the screen. A redactor can be used from any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// <para>
    /// It reads a WebM, Matroska or MP4 file, and the copy has the same format. The areas become black before the pictures are encoded again, so the
    /// copy does not have what was there. Only the parts around these times are encoded again, with a little loss. The rest is copied
    /// without a change. Only a copy without them can be made of MP4 files with sound in AAC, subtitles, chapters or
    /// covers, and of Matroska files with attached files or SRT subtitles, see <see cref="DropTracks"/>.
    /// </para>
    /// <para>
    /// An area is hidden longer than asked, never shorter: for whole pictures, since a picture stays on the screen until the next one, and
    /// from 100 ms before.
    /// </para>
    /// <para>
    /// During this time, pictures where nothing changes outside of the areas are left out, except key frames: when somebody types a
    /// password, their number would tell its length. Faint changes, such as a highlight under the mouse, are only shown with the next
    /// picture.
    /// </para>
    /// <para>
    /// This does not hide the original file, which does not change: delete it if nobody must see it, with the thumbnails, clips and copies
    /// made before. It does not hide the same content at another time or place on the screen, in the sound, and in the texts, unless they
    /// are removed. A few pictures can also stay on a still screen, and more in a VP8 recording of the lowest quality. The rest of the pictures was
    /// encoded a little differently because of the hidden content, in a way that cannot be seen: somebody who has the exact screen could
    /// try passwords until everything is the same.
    /// </para>
    /// </remarks>
    public sealed class XmfRedactor : IDisposable
    {
        private readonly RedactorHandle handle;

        private sealed class RedactorHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private RedactorHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Close(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRedactor_Open")]
            public static extern RedactorHandle Open(byte[] inputPath, out int error);

            [DllImport(Lib, EntryPoint = "XmfRedactor_Close")]
            public static extern void Close(IntPtr redactor);

            [DllImport(Lib, EntryPoint = "XmfRedactor_AddArea")]
            public static extern int AddArea(RedactorHandle redactor, in XmfRedactArea area);

            [DllImport(Lib, EntryPoint = "XmfRedactor_SilenceSound")]
            public static extern int SilenceSound(RedactorHandle redactor, ulong start, ulong end);

            [DllImport(Lib, EntryPoint = "XmfRedactor_RemoveTexts")]
            public static extern int RemoveTexts(RedactorHandle redactor, ulong start, ulong end);

            [DllImport(Lib, EntryPoint = "XmfRedactor_RemoveTags")]
            public static extern void RemoveTags(RedactorHandle redactor);

            [DllImport(Lib, EntryPoint = "XmfRedactor_DropTransparency")]
            public static extern void DropTransparency(RedactorHandle redactor);

            [DllImport(Lib, EntryPoint = "XmfRedactor_DropTracks")]
            public static extern void DropTracks(RedactorHandle redactor);

            [DllImport(Lib, EntryPoint = "XmfRedactor_Run")]
            public static extern int Run(RedactorHandle redactor, byte[] outputPath, XmfProgress.Function progress, IntPtr context);

            [DllImport(Lib, EntryPoint = "XmfRedactor_GetRemainingTexts")]
            public static extern ulong GetRemainingTexts(RedactorHandle redactor);

            [DllImport(Lib, EntryPoint = "XmfRedactor_GetLostPictures")]
            public static extern ulong GetLostPictures(RedactorHandle redactor);
        }

        /// <summary>Opens a WebM or MP4 file. Its content tells which one it is, and not its name.</summary>
        /// <exception cref="XmfWebMException">
        /// The file cannot be read, has no video, or is encrypted: <see cref="XmfWebMEncryption.ChangeKey"/> makes a copy without encryption.
        /// </exception>
        /// <exception cref="XmfDecodeException">
        /// There is no decoder for the video, or there are several ones.
        /// </exception>
        public XmfRedactor(string inputPath)
        {
            if (inputPath == null)
            {
                throw new ArgumentNullException(nameof(inputPath));
            }

            this.handle = Ffi.Open(Encoding.UTF8.GetBytes(inputPath + "\0"), out int error);
            if (this.handle == null || this.handle.IsInvalid)
            {
                throw XmfProgress.ToException(error);
            }
        }

        /// <summary>
        /// Hides an area during a time. It grows to even positions, so it can be a little larger. There can be several ones, also at the
        /// same time.
        /// </summary>
        /// <exception cref="XmfWebMException">
        /// The area is empty or not entirely in the pictures, or the time is empty or starts after the end of the recording: nothing
        /// would be hidden there.
        /// </exception>
        public void AddArea(XmfRedactArea area)
        {
            area.StructSize = (uint)Marshal.SizeOf<XmfRedactArea>();
            Check(Ffi.AddArea(this.handle, in area));
        }

        /// <summary>
        /// Replaces the sound of a time by silence. The rest of the sound is copied without a change. It is silent for longer than asked,
        /// never shorter: usually up to 40 ms before and after. Nothing happens if there is no sound at that time.
        /// </summary>
        /// <param name="start">In nanoseconds.</param>
        /// <param name="end">In nanoseconds. It can be <see cref="ulong.MaxValue"/>, for all the rest.</param>
        /// <exception cref="XmfWebMException">The time is empty or starts after the end of the recording.</exception>
        /// <exception cref="XmfDecodeException">
        /// The file has other sound than Opus with one or two channels, such as Vorbis. Nothing is then silent.
        /// </exception>
        public void SilenceSound(ulong start, ulong end)
        {
            Check(Ffi.SilenceSound(this.handle, start, end));
        }

        /// <summary>
        /// Removes the events, subtitles and chapters of a time, also those that only have a part in it, and from 100 ms before. Without
        /// this, they stay: see <see cref="RemainingTexts"/>.
        /// </summary>
        /// <param name="start">In nanoseconds.</param>
        /// <param name="end">In nanoseconds. It can be <see cref="ulong.MaxValue"/>, for all the rest.</param>
        /// <exception cref="XmfWebMException">The time is empty or starts after the end of the recording.</exception>
        public void RemoveTexts(ulong start, ulong end)
        {
            Check(Ffi.RemoveTexts(this.handle, start, end));
        }

        /// <summary>
        /// Removes the title of the file and all its tags, which have no time. The names of the tracks stay.
        /// </summary>
        public void RemoveTags()
        {
            Ffi.RemoveTags(this.handle);
        }

        /// <summary>
        /// Accepts to lose the transparency of the pictures. Without this, <see cref="Run"/> fails with an
        /// <see cref="XmfDecodeException"/> if there is an area and the pictures are transparent.
        /// </summary>
        /// <remarks>
        /// This is not needed for a file that only says that it is transparent, as when a browser records a canvas: <see cref="Run"/>
        /// first looks at all the pictures. The colors of the transparent pixels can then be seen, if the recording has some.
        /// </remarks>
        public void DropTransparency()
        {
            Ffi.DropTransparency(this.handle);
        }

        /// <summary>
        /// Accepts that the copy of a file of another program does not have all its sound and texts. Without this,
        /// <see cref="Run"/> fails with an <see cref="XmfDecodeException"/> when an MP4 file has sound in another codec than Opus, such
        /// as AAC, a second sound, subtitles, chapters or covers, which can show what has to be hidden. It also does when a Matroska file has attached files, or texts that WebM
        /// does not have, such as SRT.
        /// </summary>
        public void DropTracks()
        {
            Ffi.DropTracks(this.handle);
        }

        /// <summary>
        /// After <see cref="Run"/>, how many events, subtitles and chapters of the time of an area are still in the copy. They can tell
        /// what is hidden.
        /// </summary>
        public ulong RemainingTexts => Ffi.GetRemainingTexts(this.handle);

        /// <summary>
        /// After <see cref="Run"/>, how many pictures could not be decoded. They are not in the copy, and the one before stays on the
        /// screen.
        /// </summary>
        public ulong LostPictures => Ffi.GetLostPictures(this.handle);

        /// <summary>
        /// Writes the copy, then reads it again to check that the black areas are black, and that the sound is silent. This can take minutes, so do not call it on the thread
        /// of a window.
        /// </summary>
        /// <remarks>
        /// The copy appears when it is complete and right: until then, it is in the same folder with ".part" after its name. After an
        /// exception, there is no copy, and a file that was there before is the same.
        /// </remarks>
        /// <param name="outputPath">
        /// Path of the copy. A file that is already there is replaced, but it cannot be the recording.
        /// </param>
        /// <param name="progress">
        /// Receives a number from 0 to 1, several times per second. If it throws an exception, the work stops, and this method throws the
        /// same one.
        /// </param>
        /// <param name="cancellationToken">Stops the work.</param>
        /// <exception cref="OperationCanceledException">The token stopped the work.</exception>
        /// <exception cref="XmfWebMException">
        /// The recording cannot be read, too much of it is damaged (<see cref="XmfWebMError.InvalidFile"/>), the copy cannot be written, there
        /// is nothing to hide (<see cref="XmfWebMError.Nothing"/>), or something is not hidden in the copy (<see cref="XmfWebMError.NotHidden"/>).
        /// </exception>
        /// <exception cref="XmfDecodeException">
        /// The pictures cannot be encoded again, for example if they have more than 8 bits.
        /// </exception>
        public void Run(string outputPath, IProgress<double> progress = null, CancellationToken cancellationToken = default)
        {
            if (outputPath == null)
            {
                throw new ArgumentNullException(nameof(outputPath));
            }

            byte[] path = Encoding.UTF8.GetBytes(outputPath + "\0");
            Check(XmfProgress.Run(
                (report, context) => Ffi.Run(this.handle, path, report, context),
                progress,
                cancellationToken));
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        private static void Check(int result)
        {
            if (result < 0)
            {
                throw XmfProgress.ToException(result);
            }
        }
    }
}
