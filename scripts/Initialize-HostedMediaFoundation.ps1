#Requires -Version 5.1
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $env:OS -ne 'Windows_NT') {
    throw 'Media Foundation prerequisite changes are restricted to disposable GitHub-hosted Windows runners.'
}
$operatingSystem = Get-CimInstance Win32_OperatingSystem
if ($operatingSystem.ProductType -ne 1) {
    Import-Module ServerManager -ErrorAction Stop
    $feature = Get-WindowsFeature -Name Server-Media-Foundation -ErrorAction Stop
    if ($null -eq $feature) { throw 'This hosted Windows Server does not expose Server-Media-Foundation.' }
    if (-not $feature.Installed) {
        $installation = Install-WindowsFeature -Name Server-Media-Foundation -ErrorAction Stop
        if (-not $installation.Success) { throw 'Hosted Media Foundation installation failed.' }
        if ($installation.RestartNeeded.ToString() -ne 'No') {
            throw 'Hosted Media Foundation requires a runner restart. Use an image with the feature preinstalled; do not run or report helper readiness before restart.'
        }
        if (-not (Get-WindowsFeature -Name Server-Media-Foundation -ErrorAction Stop).Installed) {
            throw 'Hosted Media Foundation did not reach Installed state.'
        }
    }
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class HostedMediaFoundation {
    [StructLayout(LayoutKind.Sequential)]
    private struct OutputType {
        public Guid MajorType;
        public Guid Subtype;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadLibraryEx(string name, IntPtr file, uint flags);
    [DllImport("kernel32.dll")]
    private static extern bool FreeLibrary(IntPtr module);
    [DllImport("ole32.dll", ExactSpelling = true)]
    private static extern int CoInitializeEx(IntPtr reserved, uint flags);
    [DllImport("ole32.dll", ExactSpelling = true)]
    private static extern void CoUninitialize();
    [DllImport("mfplat.dll", ExactSpelling = true)]
    private static extern int MFStartup(uint version, uint flags);
    [DllImport("mfplat.dll", ExactSpelling = true)]
    private static extern int MFShutdown();
    [DllImport("mfplat.dll", ExactSpelling = true)]
    private static extern int MFTEnumEx(
        Guid category, uint flags, IntPtr inputType, ref OutputType outputType,
        out IntPtr activations, out uint count);

    public static void Verify(bool isServer) {
        string[] libraries = { "mfplat.dll", "mf.dll", "mfreadwrite.dll" };
        foreach (string library in libraries) {
            IntPtr module = LoadLibraryEx(library, IntPtr.Zero, 0x00000800);
            if (module == IntPtr.Zero) {
                throw new InvalidOperationException("Hosted Media Foundation cannot load system " + library + "; Windows error " + Marshal.GetLastWin32Error() + ".");
            }
            FreeLibrary(module);
        }
        int apartment = CoInitializeEx(IntPtr.Zero, 0);
        // PowerShell can already own an STA; use that apartment without uninitializing it.
        if (apartment < 0 && apartment != unchecked((int)0x80010106)) {
            Marshal.ThrowExceptionForHR(apartment);
        }
        bool started = false;
        IntPtr activations = IntPtr.Zero;
        uint count = 0;
        try {
            Marshal.ThrowExceptionForHR(MFStartup(0x00020070, 0));
            started = true;
            OutputType output = new OutputType {
                MajorType = new Guid("73646976-0000-0010-8000-00aa00389b71"),
                Subtype = new Guid("34363248-0000-0010-8000-00aa00389b71")
            };
            int enumeration = MFTEnumEx(
                new Guid("f79eac7d-e545-4387-bdee-d647d7bde42a"),
                0x3f, IntPtr.Zero, ref output, out activations, out count);
            if (enumeration < 0) {
                if (!isServer) Marshal.ThrowExceptionForHR(enumeration);
                Console.WriteLine("Hosted Windows Server H.264 encoder enumeration is unavailable (HRESULT 0x{0:X8}). MF DLL loading/startup passed; capture and encoder operation are NOT verified.", unchecked((uint)enumeration));
            } else {
                Console.WriteLine("Hosted Media Foundation DLL loading/startup passed; H.264 encoder enumeration found {0} transform(s). This is diagnostic only: Windows Server/headless runners do not establish Windows 10/11 capture, encoder operation or throughput.", count);
            }
        } finally {
            if (activations != IntPtr.Zero) {
                for (uint index = 0; index < count; index++) {
                    IntPtr activation = Marshal.ReadIntPtr(activations, checked((int)index * IntPtr.Size));
                    if (activation != IntPtr.Zero) Marshal.Release(activation);
                }
                Marshal.FreeCoTaskMem(activations);
            }
            try {
                if (started) Marshal.ThrowExceptionForHR(MFShutdown());
            } finally {
                if (apartment >= 0) CoUninitialize();
            }
        }
    }
}
'@
[HostedMediaFoundation]::Verify($operatingSystem.ProductType -ne 1)
