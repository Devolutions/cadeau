using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Changes the title, tags, chapters and attached files of a finished WebM or Matroska file, without a copy. This takes the same short
    /// time for any size. Choose what to change, then call <see cref="Apply"/>, also for several files.
    /// </summary>
    /// <remarks>An object can be used from any thread, but only by one at a time.</remarks>
    public sealed class XmfWebMChanges : IDisposable
    {
        private readonly ChangesHandle handle;

        private sealed class ChangesHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private ChangesHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_New")]
            public static extern ChangesHandle New();

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_Free")]
            public static extern void Free(IntPtr changes);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_SetTitle")]
            public static extern int SetTitle(ChangesHandle changes, byte[] title);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_RemoveTags")]
            public static extern int RemoveTags(ChangesHandle changes, byte[] name);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_AddTag")]
            public static extern int AddTag(ChangesHandle changes, ref XmfWebMTagInfo tag);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_RemoveChapters")]
            public static extern int RemoveChapters(ChangesHandle changes);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_AddChapter")]
            public static extern int AddChapter(ChangesHandle changes, ref XmfWebMChapterInfo chapter);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_RemoveAttachment")]
            public static extern int RemoveAttachment(ChangesHandle changes, uint index);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_AddAttachment")]
            public static extern int AddAttachment(ChangesHandle changes, ref XmfWebMAttachmentInfo attachment, byte[] path);

            [DllImport(Lib, EntryPoint = "XmfWebMChanges_Apply")]
            public static extern int Apply(ChangesHandle changes, byte[] path);
        }

        /// <exception cref="XmfWebMException">There is not enough memory.</exception>
        public XmfWebMChanges()
        {
            this.handle = Ffi.New();
            if (this.handle.IsInvalid)
            {
                throw new XmfWebMException(XmfWebMError.Internal);
            }
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        /// <summary>Replaces the title. Null or an empty one removes it.</summary>
        public void SetTitle(string title)
        {
            XmfWebMException.Check(Ffi.SetTitle(this.handle, XmfWebMWriter.ToText(title)));
        }

        /// <summary>
        /// Removes the tags about the whole file that have a name. To replace a tag, call this and <see cref="AddTag"/>, in any order.
        /// </summary>
        /// <exception cref="XmfWebMException">The name is empty.</exception>
        public void RemoveTags(string name)
        {
            byte[] text = XmfWebMWriter.ToText(name ?? throw new ArgumentNullException(nameof(name)));
            XmfWebMException.Check(Ffi.RemoveTags(this.handle, text));
        }

        /// <summary>Removes all the tags of the file, also those about tracks, and none of <see cref="AddTag"/>.</summary>
        public void RemoveAllTags()
        {
            XmfWebMException.Check(Ffi.RemoveTags(this.handle, null));
        }

        /// <summary>Adds a tag about the whole file.</summary>
        /// <exception cref="XmfWebMException">There is no name or no value, or the tag is about a track.</exception>
        public void AddTag(XmfWebMTag tag)
        {
            XmfWebMWriter.Pass(tag, (ref XmfWebMTagInfo info) => Ffi.AddTag(this.handle, ref info));
        }

        /// <summary>Removes all the chapters of the file, and none of <see cref="AddChapter"/>.</summary>
        public void RemoveChapters()
        {
            XmfWebMException.Check(Ffi.RemoveChapters(this.handle));
        }

        /// <summary>
        /// Adds a chapter to a new list, which replaces all the chapters of the file. To keep them, add them too: see
        /// <see cref="XmfWebMReader.GetChapters"/>.
        /// </summary>
        public void AddChapter(XmfWebMChapter chapter)
        {
            XmfWebMWriter.Pass(chapter, (ref XmfWebMChapterInfo info) => Ffi.AddChapter(this.handle, ref info));
        }

        /// <summary>Removes an attached file.</summary>
        /// <param name="index">Its position in <see cref="XmfWebMReader.GetAttachments"/>, which does not change when others are removed.</param>
        public void RemoveAttachment(int index)
        {
            if (index < 0)
            {
                throw new ArgumentOutOfRangeException(nameof(index));
            }

            XmfWebMException.Check(Ffi.RemoveAttachment(this.handle, (uint)index));
        }

        /// <summary>
        /// Attaches a file after the other ones. Only Matroska files can have some. Players look for a cover ("cover.jpg") and for fonts by
        /// their names and types.
        /// </summary>
        /// <param name="attachment">The name is necessary. The size is not used.</param>
        /// <param name="path">File that has the content. <see cref="Apply"/> reads it.</param>
        /// <exception cref="XmfWebMException">There is no name.</exception>
        public void AddAttachment(XmfWebMAttachment attachment, string path)
        {
            if (attachment == null)
            {
                throw new ArgumentNullException(nameof(attachment));
            }

            byte[] file = XmfWebMWriter.ToText(path ?? throw new ArgumentNullException(nameof(path)));
            XmfWebMAttachmentInfo info = new XmfWebMAttachmentInfo
            {
                StructSize = (uint)Marshal.SizeOf<XmfWebMAttachmentInfo>(),
            };
            GCHandle name = GCHandle.Alloc(XmfWebMWriter.ToText(attachment.Name), GCHandleType.Pinned);
            GCHandle mediaType = GCHandle.Alloc(XmfWebMWriter.ToText(attachment.MediaType), GCHandleType.Pinned);
            GCHandle description = GCHandle.Alloc(XmfWebMWriter.ToText(attachment.Description), GCHandleType.Pinned);
            try
            {
                info.Name = name.AddrOfPinnedObject();
                info.MediaType = mediaType.AddrOfPinnedObject();
                info.Description = description.AddrOfPinnedObject();
                XmfWebMException.Check(Ffi.AddAttachment(this.handle, ref info, file));
            }
            finally
            {
                name.Free();
                mediaType.Free();
                description.Free();
            }
        }

        /// <summary>
        /// Changes a file, which must not be in use elsewhere. The frames and their index do not move. What is removed is erased from the
        /// file, but not from its disk: an old copy can still be there.
        /// </summary>
        /// <exception cref="XmfWebMException">
        /// With these errors, the file is not changed. <see cref="XmfWebMError.NoRoom"/>: a title is too long for the free place at the start of a
        /// WebM file, or the recording was not finished, for example, but a copy of it can be changed. <see cref="XmfWebMError.Signature"/>: the
        /// file is signed. <see cref="XmfWebMError.Argument"/>: a chapter or a tag is not valid, there is no such attached file, or it is a
        /// WebM file, which cannot have some.
        /// </exception>
        public void Apply(string path)
        {
            byte[] file = XmfWebMWriter.ToText(path ?? throw new ArgumentNullException(nameof(path)));
            XmfWebMException.Check(Ffi.Apply(this.handle, file));
        }
    }
}
