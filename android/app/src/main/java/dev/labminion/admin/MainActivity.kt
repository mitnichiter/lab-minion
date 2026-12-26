package dev.labminion.admin

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import dev.labminion.admin.data.LabRepository
import dev.labminion.admin.ui.LabAdminApp

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val repository = LabRepository(applicationContext)
        setContent { LabAdminApp(repository) }
    }
}
