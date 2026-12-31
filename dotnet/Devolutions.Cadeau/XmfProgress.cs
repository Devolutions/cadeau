using System;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Threading;

namespace Devolutions.Cadeau
{
    /// <summary>Runs the long functions of the library, which tell their progress and can be cancelled.</summary>
    internal static class XmfProgress
    {
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        [return: MarshalAs(UnmanagedType.U1)]
        public delegate bool Function(IntPtr context, ulong done, ulong total);

        /// <summary>
        /// Calls a function of the library, and returns its result. An exception of <paramref name="progress"/> stops the work, and this
        /// method throws the same one.
        /// </summary>
        /// <param name="run">Receives the two arguments for the library, which are valid until it returns.</param>
        /// <param name="progress">Receives a number from 0 to 1. It can be null.</param>
        /// <param name="cancellationToken">Stops the work.</param>
        /// <exception cref="OperationCanceledException">The token stopped the work.</exception>
        public static int Run(Func<Function, IntPtr, int> run, IProgress<double> progress, CancellationToken cancellationToken)
        {
            cancellationToken.ThrowIfCancellationRequested();
            var caller = new Caller(progress, cancellationToken);
            GCHandle context = GCHandle.Alloc(caller);
            int result;
            try
            {
                result = run(Report, GCHandle.ToIntPtr(context));
            }
            finally
            {
                context.Free();
            }

            caller.Error?.Throw();
            if (result == (int)XmfWebMError.Cancelled)
            {
                throw new OperationCanceledException(cancellationToken);
            }

            return result;
        }

        /// <summary>Returns the exception for an error about a file or about pictures.</summary>
        public static Exception ToException(int error)
        {
            return error <= (int)XmfDecodeError.Argument && error > (int)XmfDecodeError.Argument - 99
                ? new XmfDecodeException((XmfDecodeError)error)
                : (Exception)new XmfWebMException((XmfWebMError)error);
        }

        /// <summary>What the library gives back to <see cref="OnProgress"/>.</summary>
        private sealed class Caller
        {
            private readonly IProgress<double> progress;
            private readonly CancellationToken cancellationToken;

            public Caller(IProgress<double> progress, CancellationToken cancellationToken)
            {
                this.progress = progress;
                this.cancellationToken = cancellationToken;
            }

            /// <summary>Exception of the application, which must not go through the library.</summary>
            public ExceptionDispatchInfo Error { get; private set; }

            public bool Report(ulong done, ulong total)
            {
                try
                {
                    if (this.Error != null || this.cancellationToken.IsCancellationRequested)
                    {
                        return false;
                    }

                    this.progress?.Report(total == 0 ? 0 : Math.Min(1, (double)done / total));
                    return true;
                }
                catch (Exception exception)
                {
                    this.Error = ExceptionDispatchInfo.Capture(exception);
                    return false;
                }
            }
        }

        // The delegate stays alive, and its method is static, since iOS cannot call another one.
        private static readonly Function Report = OnProgress;

        [MonoPInvokeCallback(typeof(Function))]
        private static bool OnProgress(IntPtr context, ulong done, ulong total)
        {
            return ((Caller)GCHandle.FromIntPtr(context).Target).Report(done, total);
        }

        /// <summary>The compiler for iOS finds this attribute by its name.</summary>
        [AttributeUsage(AttributeTargets.Method)]
        private sealed class MonoPInvokeCallbackAttribute : Attribute
        {
            public MonoPInvokeCallbackAttribute(Type type) { }
        }
    }
}
