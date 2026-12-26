//! Contenção de árvore de processos via Windows Job Object (ADR 034).
//!
//! Cada runner nativo é associado a um Job Object com
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` e limites opcionais de memória e CPU.
//! Ao encerrar o runner (`terminate`) ou descartar o [`JobObject`] (inclusive
//! se o agente cair), o kernel encerra toda a árvore de descendentes
//! (`Runner.Listener.exe`, `Runner.Worker.exe`, `msbuild.exe`, `cl.exe`,
//! `dart.exe`, `cmake.exe`), impedindo processos órfãos e arquivos travados.

use agent_protocol::docker::ci_runners::{parse_memory, RunnerLimits};

/// Converte o limite de núcleos pedidos (`cpus`) para a taxa de CPU do
/// Windows Job Object (`1..=10_000`, onde `10_000` equivale a 100% de todos
/// os núcleos lógicos do host).
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn cpu_rate_from_limits(cpus: f64, host_cpus: u32) -> Option<u32> {
    if !cpus.is_finite() || cpus <= 0.0 || host_cpus == 0 {
        return None;
    }
    let ratio = (cpus / f64::from(host_cpus)).clamp(0.0, 1.0);
    let rate = (ratio * 10_000.0).round() as u32;
    Some(rate.clamp(1, 10_000))
}

/// Limite de memória em bytes pronto para `JobMemoryLimit`.
#[must_use]
pub fn memory_limit_bytes(limits: &RunnerLimits) -> Option<usize> {
    let bytes = limits.memory.as_deref().and_then(parse_memory)?;
    if bytes == 0 {
        return None;
    }
    Some(usize::try_from(bytes).unwrap_or(usize::MAX))
}

#[cfg(windows)]
mod platform {
    use std::{
        io,
        mem::size_of,
        os::windows::io::RawHandle,
        ptr::{null, null_mut},
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectCpuRateControlInformation,
            JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
            JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
            JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_JOB_MEMORY,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    };

    use super::{cpu_rate_from_limits, memory_limit_bytes, RunnerLimits};

    /// Handle RAII para um Windows Job Object anônimo.
    ///
    /// As chamadas Win32 `AssignProcessToJobObject` e `TerminateJobObject` são
    /// seguras para uso concorrente sobre o mesmo handle de kernel; o handle só
    /// é fechado em [`Drop`], quando não há mais referências ativas.
    pub struct JobObject {
        handle: HANDLE,
    }

    // SAFETY: Handles de Job Object no Windows são sincronizados pelo kernel;
    // o handle só é fechado em `Drop` (`&mut self`).
    unsafe impl Send for JobObject {}
    // SAFETY: Ver acima — `AssignProcessToJobObject` e `TerminateJobObject`
    // aceitam acesso compartilhado seguro no kernel Windows.
    unsafe impl Sync for JobObject {}

    impl JobObject {
        /// Cria um Job Object anônimo com `KILL_ON_JOB_CLOSE` e os limites
        /// opcionais de memória e CPU.
        ///
        /// # Errors
        ///
        /// Erro do sistema operacional ao criar ou configurar o Job Object.
        pub fn new(limits: &RunnerLimits, host_cpus: Option<u32>) -> io::Result<Self> {
            // SAFETY: Cria um Job Object anônimo com atributos de segurança padrão.
            let handle = unsafe { CreateJobObjectW(null(), null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self { handle };
            job.configure_limits(limits, host_cpus)?;
            Ok(job)
        }

        fn configure_limits(
            &self,
            limits: &RunnerLimits,
            host_cpus: Option<u32>,
        ) -> io::Result<()> {
            // SAFETY: Struct C totalmente zerada antes de preencher os campos válidos.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Some(bytes) = memory_limit_bytes(limits) {
                flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                info.JobMemoryLimit = bytes;
            }
            info.BasicLimitInformation.LimitFlags = flags;

            let info_len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .map_err(|_| io::Error::other("tamanho de estrutura inválido"))?;
            // SAFETY: `self.handle` é um handle válido de Job Object e `info` tem
            // o tamanho exato exigido por `JobObjectExtendedLimitInformation`.
            let ok = unsafe {
                SetInformationJobObject(
                    self.handle,
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(info).cast(),
                    info_len,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }

            if let (Some(cpus), Some(total_cpus)) = (limits.cpus, host_cpus) {
                if let Some(rate) = cpu_rate_from_limits(cpus, total_cpus) {
                    let cpu_info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                        ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                            | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                        Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 { CpuRate: rate },
                    };
                    let cpu_len =
                        u32::try_from(size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>())
                            .map_err(|_| io::Error::other("tamanho de estrutura inválido"))?;
                    // SAFETY: `self.handle` é válido e `cpu_info` segue o contrato de
                    // `JobObjectCpuRateControlInformation`.
                    let cpu_ok = unsafe {
                        SetInformationJobObject(
                            self.handle,
                            JobObjectCpuRateControlInformation,
                            std::ptr::addr_of!(cpu_info).cast(),
                            cpu_len,
                        )
                    };
                    if cpu_ok == 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
            }
            Ok(())
        }

        /// Associa o processo `raw_handle` (e todos os filhos futuros dele) a
        /// este Job Object.
        ///
        /// # Errors
        ///
        /// Erro do sistema operacional se o handle for nulo ou a associação falhar.
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        pub fn assign_process(&self, raw_handle: RawHandle) -> io::Result<()> {
            if raw_handle.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "handle de processo nulo",
                ));
            }
            // SAFETY: `self.handle` é um Job Object válido e `raw_handle` é um
            // handle de processo fornecido pelo chamador.
            let ok = unsafe { AssignProcessToJobObject(self.handle, raw_handle) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Encerra imediatamente todos os processos pertencentes ao Job Object.
        pub fn terminate(&self) {
            // SAFETY: `self.handle` permanece aberto até `Drop`.
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            if ok == 0 {
                tracing::debug!(
                    error = %io::Error::last_os_error(),
                    "TerminateJobObject retornou erro"
                );
            }
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: Fecha o handle único de propriedade desta instância;
                // com `KILL_ON_JOB_CLOSE`, encerra quaisquer processos restantes.
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
                self.handle = null_mut();
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io;

    use super::RunnerLimits;

    /// Fallback inerte fora do Windows: mantém a mesma interface sem depender
    /// de `windows-sys` em builds Linux.
    #[derive(Debug, Default)]
    pub struct JobObject;

    impl JobObject {
        /// # Errors
        ///
        /// Nunca falha no fallback não-Windows.
        pub fn new(_limits: &RunnerLimits, _host_cpus: Option<u32>) -> io::Result<Self> {
            Ok(Self)
        }

        pub fn terminate(&self) {}
    }
}

pub use platform::JobObject;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taxa_de_cpu_calcula_proporcao_e_limita_faixa() {
        assert_eq!(cpu_rate_from_limits(2.0, 8), Some(2500));
        assert_eq!(cpu_rate_from_limits(4.0, 4), Some(10_000));
        assert_eq!(cpu_rate_from_limits(16.0, 4), Some(10_000));
        assert_eq!(cpu_rate_from_limits(0.0001, 8), Some(1));
        assert_eq!(cpu_rate_from_limits(0.0, 8), None);
        assert_eq!(cpu_rate_from_limits(-1.0, 8), None);
        assert_eq!(cpu_rate_from_limits(2.0, 0), None);
        assert_eq!(cpu_rate_from_limits(f64::NAN, 8), None);
    }

    #[test]
    fn memoria_do_job_converte_sufixos() {
        assert_eq!(
            memory_limit_bytes(&RunnerLimits {
                cpus: None,
                memory: Some("512m".into()),
            }),
            Some(512 * 1024 * 1024)
        );
        assert_eq!(memory_limit_bytes(&RunnerLimits::default()), None);
    }

    #[cfg(windows)]
    mod windows_tests {
        use std::{
            io::{BufRead, BufReader, Write},
            os::windows::io::AsRawHandle,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };

        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };

        use super::*;

        const STILL_ACTIVE: u32 = 259;

        fn is_process_alive(pid: u32) -> bool {
            // SAFETY: Consulta somente leitura de status do PID fornecido.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            // SAFETY: `handle` é um handle de processo válido aberto acima.
            let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
            // SAFETY: Fecha o handle aberto nesta função.
            unsafe {
                let _ = CloseHandle(handle);
            }
            ok != 0 && exit_code == STILL_ACTIVE
        }

        #[test]
        fn job_object_encerra_pai_e_filho_ao_terminar() {
            let job = JobObject::new(
                &RunnerLimits {
                    cpus: Some(2.0),
                    memory: Some("512m".into()),
                },
                Some(4),
            )
            .expect("criar JobObject");

            // O pai aguarda uma linha no stdin antes de criar o filho para
            // garantir que já esteja dentro do Job Object antes do spawn.
            let script = "[Console]::In.ReadLine() | Out-Null; \
                          $c = Start-Process -FilePath 'ping.exe' -ArgumentList '-n','30','127.0.0.1' -PassThru -WindowStyle Hidden; \
                          [Console]::Out.WriteLine($c.Id); \
                          [Console]::Out.Flush(); \
                          Start-Sleep -Seconds 30";

            let mut parent = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("iniciar powershell");

            let parent_pid = parent.id();
            job.assign_process(parent.as_raw_handle())
                .expect("associar processo pai ao JobObject");

            {
                let mut stdin = parent.stdin.take().expect("stdin");
                writeln!(stdin, "go").expect("liberar pai");
                stdin.flush().expect("flush stdin");
            }

            let stdout = parent.stdout.take().expect("stdout");
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            reader.read_line(&mut line).expect("ler PID do filho");
            let child_pid: u32 = line
                .trim()
                .parse()
                .unwrap_or_else(|_| panic!("PID inválido retornado pelo pai: '{line}'"));

            assert!(
                is_process_alive(parent_pid),
                "processo pai {parent_pid} deveria estar vivo antes do terminate"
            );
            assert!(
                is_process_alive(child_pid),
                "processo filho {child_pid} deveria estar vivo antes do terminate"
            );

            job.terminate();
            drop(job);

            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline
                && (is_process_alive(parent_pid) || is_process_alive(child_pid))
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = parent.wait();

            assert!(
                !is_process_alive(parent_pid),
                "processo pai {parent_pid} deveria ter sido encerrado pelo JobObject"
            );
            assert!(
                !is_process_alive(child_pid),
                "processo filho {child_pid} deveria ter sido encerrado pelo JobObject"
            );
        }
    }
}
