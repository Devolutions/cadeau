using Microsoft.Win32.SafeHandles;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>Chapter of an MP4 file, which lasts until the next one.</summary>
    public sealed class XmfMp4Chapter
    {
        /// <param name="start">Time where it starts, in nanoseconds.</param>
        public XmfMp4Chapter(ulong start, string title)
        {
            Start = start;
            Title = title ?? throw new ArgumentNullException(nameof(title));
        }

        /// <summary>Time where it starts, in nanoseconds.</summary>
        public ulong Start { get; }

        public string Title { get; }
    }

    /// <summary>
    /// Tags, chapters and covers of MP4 files, and of QuickTime ones (.mov), from any program. <see cref="Read"/> gives those of a file. Change the
    /// lists, then copy the file with <see cref="Write"/>.
    /// </summary>
    public sealed class XmfMp4Metadata
    {
        private sealed class MetadataHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private MetadataHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_Read")]
            public static extern MetadataHandle Read(byte[] path, out int error);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_Free")]
            public static extern void Free(IntPtr metadata);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_Write")]
            public static extern int Write(MetadataHandle metadata, byte[] inputPath, byte[] outputPath);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_GetTagCount")]
            public static extern uint GetTagCount(MetadataHandle metadata);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_GetTagName")]
            public static extern IntPtr GetTagName(MetadataHandle metadata, uint index);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_GetTagValue")]
            public static extern IntPtr GetTagValue(MetadataHandle metadata, uint index);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_SetTag")]
            public static extern int SetTag(MetadataHandle metadata, byte[] name, byte[] value);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_RemoveTags")]
            public static extern int RemoveTags(MetadataHandle metadata, byte[] name);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_GetChapterCount")]
            public static extern uint GetChapterCount(MetadataHandle metadata);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_GetChapter")]
            public static extern IntPtr GetChapter(MetadataHandle metadata, uint index, out ulong start);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_AddChapter")]
            public static extern int AddChapter(MetadataHandle metadata, ulong start, byte[] title);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_RemoveChapters")]
            public static extern void RemoveChapters(MetadataHandle metadata);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_GetCoverCount")]
            public static extern uint GetCoverCount(MetadataHandle metadata);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_GetCover")]
            public static extern IntPtr GetCover(MetadataHandle metadata, uint index, out UIntPtr size);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_AddCover")]
            public static extern int AddCover(MetadataHandle metadata, byte[] data, UIntPtr size);

            [DllImport(Lib, EntryPoint = "XmfMp4Metadata_RemoveCovers")]
            public static extern void RemoveCovers(MetadataHandle metadata);
        }

        /// <summary>
        /// Names and values. Each name is there once, whatever the case of its letters. It can be anything. Most programs know TITLE, ARTIST, ALBUM, ALBUM_ARTIST, COMPOSER, GENRE, DATE, TRACK and DISC
        /// (such as 3/12), COMMENT, DESCRIPTION, COPYRIGHT, LYRICS and ENCODER.
        /// </summary>
        public List<KeyValuePair<string, string>> Tags { get; } = new List<KeyValuePair<string, string>>();

        /// <summary>The chapters. They can be in any order.</summary>
        public List<XmfMp4Chapter> Chapters { get; } = new List<XmfMp4Chapter>();

        /// <summary>
        /// Pictures that programs show for the file, as in JPEG, PNG or BMP files. Most programs only show the first one.
        /// </summary>
        public List<byte[]> Covers { get; } = new List<byte[]>();

        /// <summary>Returns the value of a tag, or null.</summary>
        public string GetTag(string name)
        {
            foreach (KeyValuePair<string, string> tag in Tags)
            {
                if (string.Equals(tag.Key, name, StringComparison.OrdinalIgnoreCase))
                {
                    return tag.Value;
                }
            }

            return null;
        }

        /// <summary>Adds a tag, or replaces the one with this name, or removes it if the value is null or empty.</summary>
        public void SetTag(string name, string value)
        {
            if (string.IsNullOrEmpty(name))
            {
                throw new ArgumentException("A tag needs a name.", nameof(name));
            }

            Tags.RemoveAll(tag => string.Equals(tag.Key, name, StringComparison.OrdinalIgnoreCase));
            if (!string.IsNullOrEmpty(value))
            {
                Tags.Add(new KeyValuePair<string, string>(name, value));
            }
        }

        /// <summary>Reads the tags, the chapters and the covers of a file.</summary>
        /// <exception cref="XmfWebMException">The file cannot be read.</exception>
        public static XmfMp4Metadata Read(string path)
        {
            XmfMp4Metadata metadata = new XmfMp4Metadata();
            using (MetadataHandle handle = Open(path, nameof(path)))
            {
                uint count = Ffi.GetTagCount(handle);
                for (uint index = 0; index < count; index++)
                {
                    string name = ToText(Ffi.GetTagName(handle, index));
                    metadata.Tags.Add(new KeyValuePair<string, string>(name, ToText(Ffi.GetTagValue(handle, index))));
                }

                count = Ffi.GetChapterCount(handle);
                for (uint index = 0; index < count; index++)
                {
                    string title = ToText(Ffi.GetChapter(handle, index, out ulong start));
                    metadata.Chapters.Add(new XmfMp4Chapter(start, title));
                }

                count = Ffi.GetCoverCount(handle);
                for (uint index = 0; index < count; index++)
                {
                    IntPtr data = Ffi.GetCover(handle, index, out UIntPtr size);
                    byte[] cover = new byte[checked((int)size.ToUInt64())];
                    Marshal.Copy(data, cover, 0, cover.Length);
                    metadata.Covers.Add(cover);
                }
            }

            return metadata;
        }

        /// <summary>
        /// Copies a file with these tags, chapters and covers instead of its own. All its tracks are copied, without encoding them again. The index
        /// of the copy is at the start. Chapters that start after the end are left out. An encrypted file does not need its key, and stays encrypted,
        /// but anyone can read what is here.
        /// </summary>
        /// <param name="outputPath">It cannot be the input.</param>
        /// <exception cref="XmfWebMException">
        /// A file cannot be used. <see cref="XmfWebMError.Unsupported"/> means that a cover is not in JPEG, PNG or BMP. The output is not touched then.
        /// </exception>
        public void Write(string inputPath, string outputPath)
        {
            if (outputPath == null)
            {
                throw new ArgumentNullException(nameof(outputPath));
            }

            using (MetadataHandle handle = Open(inputPath, nameof(inputPath)))
            {
                Ffi.RemoveTags(handle, null);
                foreach (KeyValuePair<string, string> tag in Tags)
                {
                    XmfWebMException.Check(Ffi.SetTag(handle, ToBytes(tag.Key), ToBytes(tag.Value)));
                }

                Ffi.RemoveChapters(handle);
                foreach (XmfMp4Chapter chapter in Chapters)
                {
                    XmfWebMException.Check(Ffi.AddChapter(handle, chapter.Start, ToBytes(chapter.Title)));
                }

                Ffi.RemoveCovers(handle);
                foreach (byte[] cover in Covers)
                {
                    XmfWebMException.Check(Ffi.AddCover(handle, cover, new UIntPtr((uint)(cover?.Length ?? 0))));
                }

                XmfWebMException.Check(Ffi.Write(handle, ToBytes(inputPath), ToBytes(outputPath)));
            }
        }

        private static MetadataHandle Open(string path, string parameter)
        {
            if (path == null)
            {
                throw new ArgumentNullException(parameter);
            }

            MetadataHandle handle = Ffi.Read(ToBytes(path), out int error);
            if (handle == null || handle.IsInvalid)
            {
                throw new XmfWebMException((XmfWebMError)error);
            }

            return handle;
        }

        private static byte[] ToBytes(string text) => Encoding.UTF8.GetBytes(text + "\0");

        private static string ToText(IntPtr text)
        {
            if (text == IntPtr.Zero)
            {
                return string.Empty;
            }

            int length = 0;
            while (Marshal.ReadByte(text, length) != 0)
            {
                length++;
            }

            byte[] bytes = new byte[length];
            Marshal.Copy(text, bytes, 0, length);
            return Encoding.UTF8.GetString(bytes);
        }
    }
}
