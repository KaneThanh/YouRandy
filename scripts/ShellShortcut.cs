using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Text;

public static class ShellShortcut
{
    [ComImport, Guid("00021401-0000-0000-C000-000000000046")]
    private class ShellLink {}

    // Keep the methods in the IShellLinkW vtable order, including unused methods.
    [ComImport, Guid("000214F9-0000-0000-C000-000000000046"),
        InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IShellLinkW
    {
        void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder path,
            int capacity, IntPtr findData, int flags);
        void GetIDList(out IntPtr idList);
        void SetIDList(IntPtr idList);
        void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder description, int capacity);
        void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string description);
        void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder directory, int capacity);
        void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string directory);
        void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder arguments, int capacity);
        void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string arguments);
        void GetHotkey(out short hotkey);
        void SetHotkey(short hotkey);
        void GetShowCmd(out int showCommand);
        void SetShowCmd(int showCommand);
        void GetIconLocation([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder icon, int capacity, out int index);
        void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string icon, int index);
        void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string path, int reserved);
        void Resolve(IntPtr window, int flags);
        void SetPath([MarshalAs(UnmanagedType.LPWStr)] string path);
    }

    public static bool Save(string path, string target, string directory, bool preserveOtherTarget)
    {
        const int storageRead = 0;
        const int rawPath = 4;
        var link = (IShellLinkW)new ShellLink();
        try
        {
            var file = (IPersistFile)link;
            if (File.Exists(path))
            {
                file.Load(path, storageRead);
                if (preserveOtherTarget)
                {
                    var existing = new StringBuilder(260);
                    link.GetPath(existing, existing.Capacity, IntPtr.Zero, rawPath);
                    if (existing.Length > 0 &&
                        !String.Equals(existing.ToString(), target, StringComparison.OrdinalIgnoreCase))
                    {
                        return false;
                    }
                }
            }
            link.SetPath(target);
            link.SetWorkingDirectory(directory);
            link.SetDescription("YouRandy music player");
            if (!preserveOtherTarget)
            {
                link.SetIconLocation(target, 0);
            }
            file.Save(path, true);
            return true;
        }
        finally
        {
            Marshal.FinalReleaseComObject(link);
        }
    }
}
