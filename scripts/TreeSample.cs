using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

// Windows 11 x64 SYSTEM_PROCESS_INFORMATION. The kernel fills the process
// list in one call, including private commit, private working set and CPU.
public class ProcessReading {
    public long Pid, Parent, Born, PrivateBytes, PrivateWorkingSetBytes, CpuTicks;
    public ProcessReading(long pid, long parent, long born, long bytes, long workingSet, long cpu) {
        Pid=pid; Parent=parent; Born=born; PrivateBytes=bytes;
        PrivateWorkingSetBytes=workingSet; CpuTicks=cpu;
    }
}
public class TreeSample {
    // PrivatePageCount is a byte count despite its name. See the x64 layout at
    // https://www.geoffchappell.com/studies/windows/km/ntoskrnl/api/ex/sysinfo/process.htm
    const int PrivatePageCountOffset=0xc8, WorkingSetPrivateSizeOffset=0x08;
    [DllImport("kernel32.dll")]
    static extern SafeProcessHandle OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll")]
    static extern bool GetProcessTimes(SafeProcessHandle handle, out long born, out long exited,
        out long kernel, out long user);
    [DllImport("ntdll.dll")]
    static extern int NtQuerySystemInformation(int info, IntPtr buffer, int size, out int length);
    public static ProcessReading[] Snapshot() {
        if (IntPtr.Size != 8) throw new PlatformNotSupportedException("Use x64 PowerShell.");
        int size=1024*1024;
        while (true) {
            IntPtr buffer=Marshal.AllocHGlobal(size);
            try {
                int length;
                int status=NtQuerySystemInformation(5, buffer, size, out length);
                if (status==unchecked((int)0xc0000004)) { size=Math.Max(length, size*2); continue; }
                if (status!=0) throw new InvalidOperationException("Process query failed: "+status);
                var rows=new List<ProcessReading>();
                int offset=0;
                while (offset+PrivatePageCountOffset+sizeof(long)<=length) {
                    IntPtr p=IntPtr.Add(buffer,offset);
                    rows.Add(new ProcessReading(Marshal.ReadInt64(p,80),Marshal.ReadInt64(p,88),
                        Marshal.ReadInt64(p,32),Marshal.ReadInt64(p,PrivatePageCountOffset),
                        Marshal.ReadInt64(p,WorkingSetPrivateSizeOffset),
                        Marshal.ReadInt64(p,40)+Marshal.ReadInt64(p,48)));
                    int next=Marshal.ReadInt32(p);
                    if(next==0) break;
                    offset=checked(offset+next);
                }
                return rows.ToArray();
            } finally { Marshal.FreeHGlobal(buffer); }
        }
    }
    readonly long root, observer, rootBorn;
    Dictionary<long,long> known=new Dictionary<long,long>();
    Dictionary<long,long> lastCpu=new Dictionary<long,long>();
    Dictionary<long,SafeProcessHandle> handles=new Dictionary<long,SafeProcessHandle>();
    public TreeSample(long rootPid,long born,long observerPid) {
        root=rootPid; rootBorn=born; observer=observerPid;
    }
    public long[] Sum(ProcessReading[] rows) {
        var members=new Dictionary<long,long>();
        var byPid=new Dictionary<long,ProcessReading>();
        foreach(var row in rows) byPid[row.Pid]=row;
        foreach(var row in rows) {
            long born;
            if ((row.Pid==root && row.Born==rootBorn) ||
                (known.TryGetValue(row.Pid,out born) && born==row.Born)) members[row.Pid]=row.Born;
        }
        int previous;
        do {
            previous=members.Count;
            foreach(var row in rows) {
                long parentBorn;
                if(row.Pid!=observer && members.TryGetValue(row.Parent,out parentBorn) &&
                    row.Born>=parentBorn) members[row.Pid]=row.Born;
            }
        } while(previous!=members.Count);
        long bytes=0,workingSet=0,delta=0;
        var cpu=new Dictionary<long,long>();
        foreach(var member in members) {
            var row=byPid[member.Key];
            bytes+=row.PrivateBytes;
            workingSet+=row.PrivateWorkingSetBytes;
            long born, ticks;
            if(known.TryGetValue(row.Pid,out born) && born==row.Born &&
                lastCpu.TryGetValue(row.Pid,out ticks)) delta+=row.CpuTicks-ticks;
            else if(known.Count>0) delta+=row.CpuTicks;
            cpu[row.Pid]=row.CpuTicks;
        }
        known=members; lastCpu=cpu;
        return new long[]{workingSet,delta,members.Count,bytes};
    }
    public long[] Capture() {
        var oldCpu=lastCpu;
        var oldKnown=known;
        var totals=Sum(Snapshot());
        foreach(var previous in oldKnown) {
            long current;
            if(known.TryGetValue(previous.Key,out current) && current==previous.Value) continue;
            SafeProcessHandle handle;
            if(!handles.TryGetValue(previous.Key,out handle)) continue;
            long born,exit,kernel,user;
            if(GetProcessTimes(handle,out born,out exit,out kernel,out user) && exit!=0 && born==previous.Value)
                totals[1]+=Math.Max(0,kernel+user-oldCpu[previous.Key]);
            handle.Dispose();
            handles.Remove(previous.Key);
        }
        foreach(var process in known) {
            if(handles.ContainsKey(process.Key)) continue;
            var handle=OpenProcess(0x1000,false,(int)process.Key);
            long born,exit,kernel,user;
            if(!handle.IsInvalid && GetProcessTimes(handle,out born,out exit,out kernel,out user)
                && born==process.Value) handles.Add(process.Key,handle);
            else handle.Dispose();
        }
        return totals;
    }
}
