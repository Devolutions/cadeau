using System;
using System.Collections.Generic;
using System.IO;
using System.Net.WebSockets;
using System.Threading;

namespace Devolutions.Cadeau.Test
{
    class Program
    {
        static void TestRecorder()
        {
            uint frameWidth = 1280;
            uint frameHeight = 720;
            uint frameRate = 10;

            XmfRecorder recorder = new XmfRecorder();
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string mediaFile = Path.Combine(mediaDir, "window_dragging.rgb");
            Console.WriteLine("media dir: {0}", mediaDir);
            string outputFile = mediaFile.Replace(".rgb", ".webm");
            recorder.SetFileName(outputFile);
            recorder.SetFrameSize(frameWidth, frameHeight);
            recorder.SetFrameRate(frameRate);
            recorder.Init();

            uint surfaceWidth = frameWidth;
            uint surfaceHeight = frameHeight;
            uint surfaceStep = surfaceWidth * 4;
            uint surfaceSize = surfaceHeight * surfaceStep;

            byte[] fileData = File.ReadAllBytes(mediaFile);
            uint fileSize = (uint) fileData.Length;

            long offset = 0;

            unsafe {
                fixed (byte* ptr = fileData)
                {
                    while (offset < fileSize) {
                        uint timeout = recorder.GetTimeout();
                        Thread.Sleep((int) timeout);
                        IntPtr buffer = new IntPtr(&ptr[offset]);
                        recorder.UpdateFrame(buffer, 0, 0, surfaceWidth, surfaceHeight, surfaceStep);
                        recorder.Timeout();
                        offset += surfaceSize;
                    }
                }
            }
        }

        static void TestBipBuffer()
        {
            XmfBipBuffer bb = new XmfBipBuffer();
            nuint bufferSize = bb.GetBufferSize();

            Console.WriteLine("BufferSize: {0}", bufferSize);

            uint frameWidth = 1280;
            uint frameHeight = 720;
            uint frameRate = 10;

            XmfRecorder recorder = new XmfRecorder();
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string mediaFile = Path.Combine(mediaDir, "window_dragging.rgb");
            Console.WriteLine("media dir: {0}", mediaDir);
            string outputFile = mediaFile.Replace(".rgb", ".webm");
            recorder.SetFileName(outputFile);
            recorder.SetFrameSize(frameWidth, frameHeight);
            recorder.SetFrameRate(frameRate);
            recorder.Init();

            uint surfaceWidth = frameWidth;
            uint surfaceHeight = frameHeight;
            uint surfaceStep = surfaceWidth * 4;
            uint surfaceSize = surfaceHeight * surfaceStep;

            byte[] fileData = File.ReadAllBytes(mediaFile);
            uint fileSize = (uint) fileData.Length;

            long offset = 0;

            unsafe {
                fixed (byte* ptr = fileData)
                {
                    while (offset < fileSize) {
                        IntPtr surfaceData = new IntPtr(&ptr[offset]);
                        bb.Grow(bb.GetUsedSize() + surfaceSize);
                        int status = bb.Write(surfaceData, surfaceSize);
                        offset += surfaceSize;
                    }
                }

                byte[] surfaceBytes = new byte[surfaceSize];

                fixed (byte* ptr = surfaceBytes)
                {
                    IntPtr surfaceData = new IntPtr(ptr);

                    while (bb.GetUsedSize() > 0) {
                        uint timeout = recorder.GetTimeout();
                        Thread.Sleep((int) timeout);
                        int status = bb.Read(surfaceData, surfaceSize);
                        recorder.UpdateFrame(surfaceData, 0, 0, surfaceWidth, surfaceHeight, surfaceStep);
                        recorder.Timeout();
                    }
                }
            }
        }

        static ulong GetTickCount()
        {
            return (ulong) (DateTime.UtcNow.Ticks / TimeSpan.TicksPerMillisecond);
        }

        static void TestMkvStream()
        {
            uint frameWidth = 1280;
            uint frameHeight = 720;
            uint frameRate = 10;

            bool manualTime = true;
            ulong currentTime = GetTickCount();
            XmfMkvStream mkvStream = new XmfMkvStream();

            XmfRecorder recorder = new XmfRecorder();
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string mediaFile = Path.Combine(mediaDir, "window_dragging.rgb");
            Console.WriteLine("media dir: {0}", mediaDir);
            string outputFile = mediaFile.Replace(".rgb", ".webm");
            recorder.SetBipBuffer(mkvStream.bb);
            recorder.SetFrameSize(frameWidth, frameHeight);
            recorder.SetFrameRate(frameRate);

            if (manualTime) {
                recorder.SetCurrentTime(currentTime);
            }

            recorder.Init();

            uint surfaceWidth = frameWidth;
            uint surfaceHeight = frameHeight;
            uint surfaceStep = surfaceWidth * 4;
            uint surfaceSize = surfaceHeight * surfaceStep;

            byte[] fileData = File.ReadAllBytes(mediaFile);
            uint fileSize = (uint) fileData.Length;

            long offset = 0;

            unsafe {
                fixed (byte* ptr = fileData)
                {
                    while (offset < fileSize) {
                        uint timeout = recorder.GetTimeout();
                        Console.WriteLine("currentTime: {0}, timeout: {1}", currentTime, timeout);

                        if (manualTime) {
                            currentTime += timeout;
                            recorder.SetCurrentTime(currentTime);
                        } else {
                            Thread.Sleep((int) timeout);
                        }
                        
                        IntPtr buffer = new IntPtr(&ptr[offset]);
                        recorder.UpdateFrame(buffer, 0, 0, surfaceWidth, surfaceHeight, surfaceStep);
                        recorder.Timeout();
                        offset += surfaceSize;
                    }
                }
            }

            MemoryStream memStream = new MemoryStream();
            mkvStream.CopyTo(memStream);
            byte[] mkvBytes = memStream.ToArray();

            Console.WriteLine("MKV bytes: {0}", mkvBytes.Length);

            FileStream fs = new FileStream(outputFile, FileMode.Create, FileAccess.Write);
            fs.Write(mkvBytes, 0, mkvBytes.Length);
            fs.Flush();
        }

        static void TestImageFile()
        {
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string inputFile = Path.Combine(mediaDir, "winlogon_unlock.png");
            string outputFile = Path.Combine(mediaDir, "output.bmp");

            unsafe {
                IntPtr data = IntPtr.Zero;
                uint width = 0;
                uint height = 0;
                uint step = 0;

                if (XmfImage.LoadFile(inputFile, ref data, ref width, ref height, ref step))
                {
                    Console.WriteLine("image: {0}x{1}, step: {2}", width, height, step);
                    if (!XmfImage.SaveFile(outputFile, data, width, height, step)) {
                        Console.WriteLine("failed to save file {0}", outputFile);
                    }
                    XmfImage.FreeData(data);
                }
            }
        }

        static (string[], List<string[]>) ParsePsvFile(string filePath)
        {
            string[] headers = null;
            List<string[]> records = new List<string[]>();
            using (StreamReader reader = new StreamReader(filePath))
            {
                while (!reader.EndOfStream)
                {
                    string line = reader.ReadLine();
                    string[] fields = line.Split('|');

                    if (headers == null) {
                        headers = fields;
                    } else {
                        records.Add(fields);
                    }
                }
            }
            return (headers, records);
        }

        static void TestTranscode(string capturePath = null, string videoFile = null)
        {
            if (capturePath == null)
            {
                string currentDir = Directory.GetCurrentDirectory();
                string rootDir = Directory.GetParent(currentDir).Parent.FullName;
                string mediaDir = Path.Combine(rootDir, "media");
                capturePath = Path.Combine(mediaDir, "capture_sample");
            }

            string captureFile = Path.Combine(capturePath, "frame_meta.psv");
            videoFile ??= Path.Combine(capturePath, "video.webm");

            (string[] headers, List<string[]> records) = ParsePsvFile(captureFile);

            Console.WriteLine(string.Join("|", headers));

            string[] firstFrameSize = records[0][1].Split('x');
            uint frameWidth = uint.Parse(firstFrameSize[0]);
            uint frameHeight = uint.Parse(firstFrameSize[1]);
            uint frameRate = 10;

            ulong baseTime = GetTickCount();
            XmfRecorder recorder = new XmfRecorder();
            recorder.SetFileName(videoFile);
            recorder.SetFrameSize(frameWidth, frameHeight);
            recorder.SetFrameRate(frameRate);
            recorder.SetCurrentTime(baseTime);
            recorder.Init();

            foreach (string[] record in records)
            {
                ulong frameTime = ulong.Parse(record[0]);
                ulong currentTime = baseTime + frameTime;
                string frameSize = record[1];
                string frameFile = record[2];
                string inputFile = Path.Combine(capturePath, frameFile);

                unsafe {
                    IntPtr data = IntPtr.Zero;
                    uint width = 0;
                    uint height = 0;
                    uint step = 0;

                    if (XmfImage.LoadFile(inputFile, ref data, ref width, ref height, ref step))
                    {
                        Console.WriteLine("image: {0}x{1}, time: {2}", width, height, frameTime);

                        recorder.SetCurrentTime(currentTime);
                        // flush the previous frame up to the current time before replacing it
                        recorder.Timeout();
                        recorder.UpdateFrame(data, 0, 0, width, height, step);

                        XmfImage.FreeData(data);
                    }
                }
            }

            recorder.Uninit();
        }

        static void TestWebSocket()
        {
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string capturePath = Path.Combine(mediaDir, "capture_sample");
            string captureFile = Path.Combine(capturePath, "frame_meta.psv");

            (string[] headers, List<string[]> records) = ParsePsvFile(captureFile);

            uint frameWidth = 1920;
            uint frameHeight = 1080;
            uint frameRate = 5;

            ulong baseTime = GetTickCount();
            DateTime baseDate = DateTime.Now;

            XmfMkvStream mkvStream = new XmfMkvStream();
            XmfRecorder recorder = new XmfRecorder();
            recorder.SetBipBuffer(mkvStream.bb);
            recorder.SetFrameSize(frameWidth, frameHeight);
            recorder.SetFrameRate(frameRate);
            recorder.SetCurrentTime(baseTime);
            recorder.Init();

            string url = "ws://10.10.0.6:8384";

            // Connect to WebSocket server
            var webSocket = new ClientWebSocket();
            webSocket.ConnectAsync(new Uri(url), CancellationToken.None).Wait();

            foreach (string[] record in records)
            {
                ulong frameTime = ulong.Parse(record[0]);
                ulong currentTime = baseTime + frameTime;
                string frameSize = record[1];
                string frameFile = record[2];
                string inputFile = Path.Combine(capturePath, frameFile);

                unsafe
                {
                    IntPtr data = IntPtr.Zero;
                    uint width = 0;
                    uint height = 0;
                    uint step = 0;

                    if (XmfImage.LoadFile(inputFile, ref data, ref width, ref height, ref step))
                    {
                        Console.WriteLine("image: {0}x{1}, time: {2}", width, height, frameTime);

                        recorder.SetCurrentTime(currentTime);
                        recorder.UpdateFrame(data, 0, 0, width, height, step);
                        recorder.Timeout();

                        int usedSize = (int)mkvStream.bb.GetUsedSize();

                        if (usedSize > 0)
                        {
                            byte[] buffer = new byte[usedSize];
                            int chunkSize = mkvStream.Read(buffer);

                            if (chunkSize > 0)
                            {
                                webSocket.SendAsync(buffer.AsMemory(0, chunkSize),
                                    WebSocketMessageType.Binary, true, CancellationToken.None).AsTask().Wait();
                            }
                        }

                        XmfImage.FreeData(data);
                    }
                }
            }

            // Close the WebSocket
            webSocket.CloseAsync(WebSocketCloseStatus.NormalClosure, string.Empty, CancellationToken.None).Wait();
        }

        static void TestStreaming()
        {
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string capturePath = Path.Combine(mediaDir, "capture_sample");
            string captureFile = Path.Combine(capturePath, "frame_meta.psv");

            (string[] headers, List<string[]> records) = ParsePsvFile(captureFile);

            uint frameWidth = 1920;
            uint frameHeight = 1080;
            uint frameRate = 5;

            ulong baseTime = GetTickCount();
            DateTime baseDate = DateTime.Now;

            string serverHost = "dvls.ad.it-help.ninja";
            int serverPort = 8383;
            string destination = string.Format("tls://{0}:{1}", serverHost, serverPort);

            string streamTargetHost = "IT-HELP-WAC";
            string streamAuthToken = "4e6d8428-a6ca-4c98-9693-c6eea58fa551";
            var streamType = DucStreamType.BitmapFrame;

            string connectionId = Guid.NewGuid().ToString();
            string repositoryId = "00000000-0000-0000-0000-000000000000";
            string connectionLogId = Guid.NewGuid().ToString();

            DucStreamer streamer = new DucStreamer();

            streamer.AuthToken = streamAuthToken;
            streamer.TargetHost = streamTargetHost;
            streamer.StreamType = streamType;
            streamer.FrameWidth = frameWidth;
            streamer.FrameHeight = frameHeight;
            streamer.FrameRate = frameRate;
            streamer.Metadata.Add("ConnectionID", connectionId);
            streamer.Metadata.Add("RepositoryID", repositoryId);
            streamer.Metadata.Add("ConnectionLogID", connectionLogId);
            streamer.Metadata.Add("ConnectionType", "1");

            if (!streamer.ConnectUrl(destination))
            {
                Console.WriteLine("failed to connect to {0}:{1}", serverHost, serverPort);
                return;
            }

            XmfMkvStream mkvStream = new XmfMkvStream();
            XmfRecorder recorder = new XmfRecorder();

            if (streamer.IsRawData)
            {
                recorder.SetBipBuffer(mkvStream.bb);
                recorder.SetFrameSize(frameWidth, frameHeight);
                recorder.SetFrameRate(frameRate);
                recorder.SetCurrentTime(baseTime);
                recorder.Init();
            }

            foreach (string[] record in records)
            {
                ulong frameTime = ulong.Parse(record[0]);
                ulong currentTime = baseTime + frameTime;
                string frameSize = record[1];
                string frameFile = record[2];
                string inputFile = Path.Combine(capturePath, frameFile);

                unsafe {
                    IntPtr data = IntPtr.Zero;
                    uint width = 0;
                    uint height = 0;
                    uint step = 0;

                    if (XmfImage.LoadFile(inputFile, ref data, ref width, ref height, ref step))
                    {
                        Console.WriteLine("image: {0}x{1}, time: {2}", width, height, frameTime);

                        if (streamer.IsRawData)
                        {
                            recorder.SetCurrentTime(currentTime);
                            recorder.UpdateFrame(data, 0, 0, width, height, step);
                            recorder.Timeout();

                            int usedSize = (int)mkvStream.bb.GetUsedSize();

                            if (usedSize > 0)
                            {
                                byte[] buffer = new byte[usedSize];
                                int chunkSize = mkvStream.Read(buffer);

                                if (chunkSize > 0)
                                {
                                    streamer.SendRawData(buffer, 0, buffer.Length);
                                }
                            }
                        }
                        else
                        {
                            uint dataSize = height * step;
                            DateTime timestamp = baseDate.AddMilliseconds(frameTime);

                            streamer.SendPayload(timestamp, data, (int)dataSize);
                        }

                        XmfImage.FreeData(data);
                    }
                }
            }

            streamer.Disconnect(CancellationToken.None);
        }

        static void TestStreamingV3()
        {
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string capturePath = Path.Combine(mediaDir, "capture_sample");
            string captureFile = Path.Combine(capturePath, "frame_meta.psv");

            (string[] headers, List<string[]> records) = ParsePsvFile(captureFile);

            uint frameWidth = 1920;
            uint frameHeight = 1080;
            uint frameRate = 5;

            ulong baseTime = GetTickCount();
            DateTime baseDate = DateTime.Now;

            string destination = "";
            DucStreamer streamer = new DucStreamer();

            if (!streamer.ConnectUrl(destination))
            {
                Console.WriteLine("failed to connect to {0}", destination);
                return;
            }

            XmfMkvStream mkvStream = new XmfMkvStream();
            XmfRecorder recorder = new XmfRecorder();

            recorder.SetBipBuffer(mkvStream.bb);
            recorder.SetFrameSize(frameWidth, frameHeight);
            recorder.SetFrameRate(frameRate);
            recorder.SetCurrentTime(baseTime);
            recorder.Init();

            foreach (string[] record in records)
            {
                ulong frameTime = ulong.Parse(record[0]);
                ulong currentTime = baseTime + frameTime;
                string frameSize = record[1];
                string frameFile = record[2];
                string inputFile = Path.Combine(capturePath, frameFile);

                unsafe
                {
                    IntPtr data = IntPtr.Zero;
                    uint width = 0;
                    uint height = 0;
                    uint step = 0;

                    if (XmfImage.LoadFile(inputFile, ref data, ref width, ref height, ref step))
                    {
                        Console.WriteLine("image: {0}x{1}, time: {2}", width, height, frameTime);

                        recorder.SetCurrentTime(currentTime);
                        recorder.UpdateFrame(data, 0, 0, width, height, step);
                        recorder.Timeout();

                        int usedSize = (int)mkvStream.bb.GetUsedSize();

                        if (usedSize > 0)
                        {
                            byte[] buffer = new byte[usedSize];
                            int chunkSize = mkvStream.Read(buffer);

                            if (chunkSize > 0)
                            {
                                streamer.SendRawData(buffer, 0, buffer.Length);
                            }
                        }

                        XmfImage.FreeData(data);
                    }
                }
            }

            streamer.Disconnect(CancellationToken.None);
        }

        static void TestMuxer() {
            XmfMuxer muxer = new XmfMuxer();
            string currentDir = Directory.GetCurrentDirectory();
            string rootDir = Directory.GetParent(currentDir).Parent.FullName;
            string mediaDir = Path.Combine(rootDir, "media");
            string mediaFile = Path.Combine(mediaDir, "non-seekable-3.webm");
            string outputFile = mediaFile.Replace(".webm", "-muxed.webm");
            Console.WriteLine("media dir: {0}", mediaDir);
            Console.WriteLine("output file: {0}", outputFile);
            muxer.Remux(mediaFile, outputFile);
            muxer.Cleanup();
        }
        static void Main(string[] args)
        {
            if (args.Length > 0 && args[0] == "vpx")
            {
                VpxDecoderTests.Run();
                VpxEncoderTests.Run();
                return;
            }

            if (args.Length > 1 && args[0] == "avif")
            {
                AvifTests.Run(args[1]);
                return;
            }

            if (args.Length > 0 && args[0] == "jpeg")
            {
                JpegTests.Run();
                return;
            }

            if (args.Length > 0 && args[0] == "webp")
            {
                WebPTests.Run();
                return;
            }

            if (args.Length > 0 && args[0] == "h264")
            {
                H264Tests.Run();
                return;
            }

            if (args.Length > 1 && args[0] == "transcode")
            {
                TestTranscode(args[1], args.Length > 2 ? args[2] : null);
                return;
            }

            //TestRecorder();
            //TestBipBuffer();
            //TestMkvStream();
            //TestImageFile();
            // TestTranscode();
            //TestWebSocket();
            //TestStreaming();
            //TestStreamingV3();
            TestMuxer();
        }
    }
}
